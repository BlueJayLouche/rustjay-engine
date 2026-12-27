#[allow(unused_imports)] // Arc is used only by the macOS/recording cfg paths below
use std::sync::Arc;

#[cfg(feature = "led")]
pub mod led_output;
#[cfg(feature = "ndi")]
pub mod ndi_output;
pub mod recorder;
#[cfg(target_os = "windows")]
pub mod spout_output;
#[cfg(target_os = "macos")]
pub mod syphon_output;
#[cfg(target_os = "linux")]
pub mod v4l2_output;

#[cfg(feature = "ndi")]
use ndi_output::NdiOutputSender;

// ---------------------------------------------------------------------------
// Async GPU readback pool
// ---------------------------------------------------------------------------

/// Number of staging buffers in the pool: how many frames' readbacks can be in
/// flight. Two lost nearly every frame of a 4K recording: with nothing
/// presenting to hold the CPU back, the GPU ran more than a frame behind, so
/// the previous frame's copy was never ready and its slot was overwritten.
const READBACK_SLOTS: usize = 4;

/// Where a slot's readback stands.
enum Slot {
    Empty,
    InFlight,
    Ready,
}

/// State of a single staging buffer slot.
enum SlotState {
    /// Buffer is idle and available for a new copy.
    /// May hold a cached buffer (unmapped, ready to reuse) from the previous frame.
    Available { cached: Option<(wgpu::Buffer, u64)> },
    /// A copy has been submitted and `map_async` requested; waiting for GPU.
    Pending {
        buffer: wgpu::Buffer,
        width: u32,
        height: u32,
        /// Row stride in the staging buffer — padded to `COPY_BYTES_PER_ROW_ALIGNMENT`,
        /// so it is `>= width * 4`.
        padded_bytes_per_row: u32,
        ready: std::sync::mpsc::Receiver<bool>,
    },
}

/// Double-buffered staging pool for non-blocking GPU→CPU readback.
struct ReadbackPool {
    slots: Vec<SlotState>,
    /// Index of the slot to write into this frame.
    current: usize,
}

impl ReadbackPool {
    fn new() -> Self {
        let mut slots = Vec::with_capacity(READBACK_SLOTS);
        for _ in 0..READBACK_SLOTS {
            slots.push(SlotState::Available { cached: None });
        }
        Self { slots, current: 0 }
    }

    /// Where slot `index`'s readback stands. A failed map frees the slot.
    fn poll_slot(&mut self, index: usize) -> Slot {
        let SlotState::Pending { ready, .. } = &self.slots[index] else {
            return Slot::Empty;
        };
        match ready.try_recv() {
            Ok(true) => Slot::Ready,
            Err(std::sync::mpsc::TryRecvError::Empty) => Slot::InFlight,
            // The map failed, or its callback went away: nothing to read.
            Ok(false) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.slots[index] = SlotState::Available { cached: None };
                Slot::Empty
            }
        }
    }

    /// Read out slot `index`, which [`Self::poll_slot`] just found ready, as
    /// tight BGRA rows, and keep its buffer for reuse.
    ///
    /// `spare` is refilled rather than a new buffer allocated: a frame is
    /// 14.7 MB at 2560×1440, and a fresh one costs the kernel a page fault per
    /// page. The recorder hands its used buffers back for exactly this.
    fn take(&mut self, index: usize, spare: Option<Vec<u8>>) -> Option<(Vec<u8>, u32, u32)> {
        let SlotState::Pending {
            buffer,
            width,
            height,
            padded_bytes_per_row,
            ..
        } = std::mem::replace(
            &mut self.slots[index],
            SlotState::Available { cached: None },
        )
        else {
            return None;
        };
        let (w, h, stride) = (width, height, padded_bytes_per_row as usize);
        let row = w as usize * 4;
        let data = {
            let view = buffer
                .slice(..)
                .get_mapped_range()
                .expect("buffer mapped by map_async");
            let mut tight = spare.unwrap_or_default();
            tight.clear();
            tight.reserve(row * h as usize);
            if stride == row {
                tight.extend_from_slice(&view);
            } else {
                // Drop the per-row padding wgpu required for the copy.
                for y in 0..h as usize {
                    tight.extend_from_slice(&view[y * stride..y * stride + row]);
                }
            }
            tight
        };
        buffer.unmap();
        // Back to the slot, so submit_copy reuses it without a GPU allocation.
        self.slots[index] = SlotState::Available {
            cached: Some((buffer, stride as u64 * h as u64)),
        };
        Some((data, w, h))
    }

    /// Every finished readback, oldest first, stopping at the first still in
    /// flight so frames keep their order. Never blocks; `spare` gives each a
    /// buffer to fill.
    fn harvest_ready(
        &mut self,
        mut spare: impl FnMut() -> Option<Vec<u8>>,
    ) -> Vec<(Vec<u8>, u32, u32)> {
        let mut frames = Vec::new();
        for offset in 0..READBACK_SLOTS {
            // `current` is the next slot written, so the oldest submitted.
            let index = (self.current + offset) % READBACK_SLOTS;
            match self.poll_slot(index) {
                Slot::Ready => frames.extend(self.take(index, spare())),
                Slot::InFlight => break,
                Slot::Empty => {}
            }
        }
        frames
    }

    /// Wait for the oldest readback, the one [`Self::submit_copy`] is about to
    /// reuse, and hand it over: for a recording, which mustn't lose a frame
    /// when every slot is in flight. Bounded, so a wedged GPU only costs the
    /// frame.
    fn wait_oldest(
        &mut self,
        device: &wgpu::Device,
        spare: Option<Vec<u8>>,
    ) -> Option<(Vec<u8>, u32, u32)> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match self.poll_slot(self.current) {
                Slot::Ready => return self.take(self.current, spare),
                Slot::Empty => return None,
                Slot::InFlight if std::time::Instant::now() < deadline => {
                    device
                        .poll(wgpu::PollType::Wait {
                            submission_index: None,
                            timeout: Some(std::time::Duration::from_millis(100)),
                        })
                        .ok();
                }
                Slot::InFlight => return None,
            }
        }
    }

    /// Submit a non-blocking copy from `texture` into the current staging
    /// slot and request an async map.
    fn submit_copy(&mut self, texture: &wgpu::Texture, device: &wgpu::Device, queue: &wgpu::Queue) {
        let width = texture.width();
        let height = texture.height();
        // wgpu requires each row to start on a 256-byte boundary; widths that
        // aren't a multiple of 64 need padded rows (un-padded on harvest).
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let bytes_per_row = (width * 4).div_ceil(align) * align;
        let buffer_size = (bytes_per_row * height) as u64;

        // Extract any cached buffer from this slot (discarding Pending if GPU is too slow).
        let cached = match std::mem::replace(
            &mut self.slots[self.current],
            SlotState::Available { cached: None },
        ) {
            SlotState::Available { cached } => cached,
            SlotState::Pending { .. } => {
                log::debug!("Readback slot {} overwritten (GPU too slow)", self.current);
                None
            }
        };

        // Reuse cached buffer if it matches the required size, else allocate.
        let staging_buffer = match cached {
            Some((buf, sz)) if sz == buffer_size => buf,
            _ => device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Readback Staging"),
                size: buffer_size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }),
        };

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Readback Copy"),
        });

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        queue.submit(std::iter::once(encoder.finish()));

        // Request async map — the callback signals via channel.
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        staging_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result.is_ok());
            });

        self.slots[self.current] = SlotState::Pending {
            buffer: staging_buffer,
            width,
            height,
            padded_bytes_per_row: bytes_per_row,
            ready: rx,
        };

        self.current = (self.current + 1) % READBACK_SLOTS;
    }

    /// Drain any pending slots (used during shutdown / output stop).
    fn drain(&mut self, device: &wgpu::Device) {
        for slot in &mut self.slots {
            if matches!(slot, SlotState::Pending { .. }) {
                // Poll once to let the GPU finish, then discard. Bounded: this
                // runs on shutdown, and an unbounded wait against a wedged GPU
                // submission path leaves the process unkillable in exit state.
                device
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(std::time::Duration::from_millis(250)),
                    })
                    .ok();
                if let SlotState::Pending { buffer, .. } =
                    std::mem::replace(slot, SlotState::Available { cached: None })
                {
                    drop(buffer);
                }
            }
            // Available slots may hold a cached buffer; dropped when ReadbackPool drops.
        }
    }
}

// ---------------------------------------------------------------------------
// OutputManager
// ---------------------------------------------------------------------------

/// Manages all video outputs
pub struct OutputManager {
    /// NDI network output
    #[cfg(feature = "ndi")]
    ndi_output: Option<NdiOutputSender>,

    /// Syphon output (macOS)
    #[cfg(target_os = "macos")]
    syphon_output: Option<syphon_output::SyphonOutput>,

    /// Spout output (Windows).
    #[cfg(target_os = "windows")]
    spout_output: Option<spout_output::SpoutOutput>,

    /// V4L2 loopback output (Linux)
    #[cfg(target_os = "linux")]
    v4l2_output: Option<v4l2_output::V4l2LoopbackOutput>,

    /// Mapped-LED (sACN) output — drives a recovered ledmap.json from the frame.
    #[cfg(feature = "led")]
    led_output: Option<led_output::LedOutput>,

    /// Async readback pool for CPU-path outputs (NDI, V4L2, Recorder).
    readback_pool: ReadbackPool,

    /// Disk recorder (ffmpeg subprocess).
    recorder: Option<recorder::Recorder>,
    /// What the take was started with, so it can carry on at a new size: see
    /// [`Self::carry_on_at`]. Set while recording, between takes included.
    take: Option<Take>,
    /// Between takes, the size frames have been coming at, and since when.
    resized: Option<((u32, u32), std::time::Instant)>,

    frame_count: u64,
}

impl OutputManager {
    /// Create a new output manager
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "ndi")]
            ndi_output: None,
            #[cfg(target_os = "macos")]
            syphon_output: None,
            #[cfg(target_os = "windows")]
            spout_output: None,
            #[cfg(target_os = "linux")]
            v4l2_output: None,
            #[cfg(feature = "led")]
            led_output: None,
            readback_pool: ReadbackPool::new(),
            recorder: None,
            take: None,
            resized: None,
            frame_count: 0,
        }
    }

    /// Start disk recording.
    pub fn start_recording(
        &mut self,
        path: &std::path::Path,
        width: u32,
        height: u32,
        fps: f32,
        codec: recorder::RecorderCodec,
        audio_device: Option<&str>,
    ) -> anyhow::Result<()> {
        if self.recorder.is_some() {
            return Err(anyhow::anyhow!("Recording already in progress"));
        }
        let rec = recorder::Recorder::start(path, width, height, fps, codec, audio_device)?;
        self.recorder = Some(rec);
        self.take = Some(Take {
            path: path.to_path_buf(),
            fps,
            codec,
            audio_device: audio_device.map(str::to_owned),
        });
        Ok(())
    }

    /// Stop disk recording; the file finishes in the background (see
    /// [`recorder::wait_for_finishing`]).
    pub fn stop_recording(&mut self) {
        self.take = None;
        self.resized = None;
        if let Some(rec) = self.recorder.take() {
            rec.finish_in_background();
        }
    }

    /// Whether disk recording is active.
    ///
    /// Includes the moment between a take that ended at a resize and the next
    /// one, see [`Self::carry_on_at`].
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some() || self.take.is_some()
    }

    /// Start NDI output
    #[cfg(feature = "ndi")]
    pub fn start_ndi(
        &mut self,
        name: &str,
        width: u32,
        height: u32,
        include_alpha: bool,
    ) -> anyhow::Result<()> {
        let sender = NdiOutputSender::new(name, width, height, include_alpha)?;
        self.ndi_output = Some(sender);
        log::info!("NDI output started: {} ({}x{})", name, width, height);
        Ok(())
    }

    /// Start NDI output (errors; NDI feature disabled).
    #[cfg(not(feature = "ndi"))]
    pub fn start_ndi(
        &mut self,
        _name: &str,
        _width: u32,
        _height: u32,
        _include_alpha: bool,
    ) -> anyhow::Result<()> {
        Err(anyhow::anyhow!(
            "NDI support not compiled. Enable the 'ndi' feature."
        ))
    }

    /// Stop NDI output
    #[cfg(feature = "ndi")]
    pub fn stop_ndi(&mut self) {
        if self.ndi_output.take().is_some() {
            log::info!("NDI output stopped");
        }
    }

    /// Stop NDI output (no-op; NDI feature disabled).
    #[cfg(not(feature = "ndi"))]
    pub fn stop_ndi(&mut self) {}

    /// Whether any output (recorder or any sender) is currently active. Used to
    /// gate the per-frame surface copy + `submit_frame`.
    pub fn has_active_output(&self) -> bool {
        self.is_recording()
            || self.is_ndi_active()
            || self.is_syphon_active()
            || self.is_spout_active()
            || self.is_v4l2_active()
            || self.is_led_active()
    }

    /// Start Syphon output (macOS only)
    #[cfg(target_os = "macos")]
    pub fn start_syphon(
        &mut self,
        server_name: &str,
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
    ) -> anyhow::Result<()> {
        let syphon = syphon_output::SyphonOutput::new(server_name, device, queue)?;
        self.syphon_output = Some(syphon);
        log::info!("Syphon output started: {}", server_name);
        Ok(())
    }

    /// Stop Syphon output (macOS only)
    #[cfg(target_os = "macos")]
    pub fn stop_syphon(&mut self) {
        if self.syphon_output.take().is_some() {
            log::info!("Syphon output stopped");
        }
    }

    /// Start Spout output (Windows only)
    #[cfg(target_os = "windows")]
    pub fn start_spout(&mut self, sender_name: &str) -> anyhow::Result<()> {
        let spout = spout_output::SpoutOutput::new(sender_name)?;
        self.spout_output = Some(spout);
        log::info!("Spout output started: {}", sender_name);
        Ok(())
    }

    /// Stop Spout output (Windows only)
    #[cfg(target_os = "windows")]
    pub fn stop_spout(&mut self) {
        if self.spout_output.take().is_some() {
            log::info!("Spout output stopped");
        }
    }

    /// Check if Spout is active (Windows only)
    #[cfg(target_os = "windows")]
    pub fn is_spout_active(&self) -> bool {
        self.spout_output.is_some()
    }

    /// Whether Spout output is active (always `false` on non-Windows).
    #[cfg(not(target_os = "windows"))]
    pub fn is_spout_active(&self) -> bool {
        false
    }

    /// Start V4L2 loopback output (Linux only).
    #[cfg(target_os = "linux")]
    pub fn start_v4l2(&mut self, device_path: &str, width: u32, height: u32) -> anyhow::Result<()> {
        let output = v4l2_output::V4l2LoopbackOutput::new(device_path, width, height)?;
        self.v4l2_output = Some(output);
        log::info!("V4L2 output started on {}", device_path);
        Ok(())
    }

    /// Stop V4L2 loopback output (Linux only)
    #[cfg(target_os = "linux")]
    pub fn stop_v4l2(&mut self) {
        if self.v4l2_output.take().is_some() {
            log::info!("V4L2 output stopped");
        }
    }

    /// Check if V4L2 is active (Linux only)
    #[cfg(target_os = "linux")]
    pub fn is_v4l2_active(&self) -> bool {
        self.v4l2_output.is_some()
    }

    /// Whether V4L2 output is active (always `false` on non-Linux).
    #[cfg(not(target_os = "linux"))]
    pub fn is_v4l2_active(&self) -> bool {
        false
    }

    /// Start mapped-LED (sACN) output from a `ledmap.json`.
    #[cfg(feature = "led")]
    pub fn start_led(&mut self, map_path: &std::path::Path, priority: u8) -> anyhow::Result<()> {
        let out = led_output::LedOutput::new(map_path, priority)?;
        log::info!(
            "LED output started: {} LEDs from {}",
            out.led_count(),
            map_path.display()
        );
        self.led_output = Some(out);
        Ok(())
    }

    /// Start mapped-LED output (errors; `led` feature disabled).
    #[cfg(not(feature = "led"))]
    pub fn start_led(&mut self, _map_path: &std::path::Path, _priority: u8) -> anyhow::Result<()> {
        Err(anyhow::anyhow!(
            "LED output not compiled. Enable the 'led' feature."
        ))
    }

    /// Stop mapped-LED output (blacks out the strip first).
    #[cfg(feature = "led")]
    pub fn stop_led(&mut self) {
        if let Some(out) = self.led_output.take() {
            out.blackout();
            log::info!("LED output stopped");
        }
    }

    /// Stop mapped-LED output (no-op; `led` feature disabled).
    #[cfg(not(feature = "led"))]
    pub fn stop_led(&mut self) {}

    /// Whether mapped-LED output is active.
    #[cfg(feature = "led")]
    pub fn is_led_active(&self) -> bool {
        self.led_output.is_some()
    }

    /// Whether mapped-LED output is active (always `false`; `led` feature off).
    #[cfg(not(feature = "led"))]
    pub fn is_led_active(&self) -> bool {
        false
    }

    /// Set the LED placement quad (`[TL, TR, BR, BL]` in `[0,1]`), or `None` for
    /// whole-canvas. No-op if LED output isn't running.
    #[cfg(feature = "led")]
    pub fn set_led_placement(&mut self, quad: Option<[[f32; 2]; 4]>) {
        if let Some(led) = &mut self.led_output {
            led.set_placement(quad);
        }
    }

    /// Set the LED placement quad (no-op; `led` feature disabled).
    #[cfg(not(feature = "led"))]
    pub fn set_led_placement(&mut self, _quad: Option<[[f32; 2]; 4]>) {}

    /// Returns true if any CPU-path output (NDI, V4L2, Spout, Recorder, LED) needs readback.
    // The cfg-gated arms compile out on some targets, leaving an `if … { return true } false`.
    #[allow(clippy::needless_bool)]
    fn needs_readback(&self) -> bool {
        if self.is_recording() {
            return true;
        }
        #[cfg(feature = "ndi")]
        if self
            .ndi_output
            .as_ref()
            .is_some_and(|ndi| ndi.has_connections())
        {
            return true;
        }
        #[cfg(target_os = "windows")]
        if self.spout_output.is_some() {
            return true;
        }
        #[cfg(target_os = "linux")]
        if self.v4l2_output.is_some() {
            return true;
        }
        #[cfg(feature = "led")]
        if self.led_output.is_some() {
            return true;
        }
        false
    }

    /// Whether frames have come at `size` for [`RESIZE_SETTLE`]; a new size
    /// starts the count.
    fn settled_at(&mut self, size: (u32, u32)) -> bool {
        match self.resized {
            Some((s, since)) if s == size => since.elapsed() >= RESIZE_SETTLE,
            _ => {
                self.resized = Some((size, std::time::Instant::now()));
                false
            }
        }
    }

    /// Between takes after a resize (see `deliver`): once frames have come at
    /// one size for [`RESIZE_SETTLE`], start the next take at it with the
    /// same settings, named `-2`, `-3`, …. Returns whether `size`'s frame goes
    /// to that take.
    fn carry_on_at(&mut self, size: (u32, u32)) -> bool {
        if !self.settled_at(size) {
            return false;
        }
        let Some(take) = self.take.take() else {
            return false;
        };
        self.resized = None;
        let (w, h) = size;
        log::info!(
            "[OutputManager] frames are {w}x{h} now: the recording carries on in a new file"
        );
        let audio = take.audio_device.as_deref();
        if let Err(e) = self.start_recording(&take.path, w, h, take.fps, take.codec, audio) {
            log::error!("[OutputManager] the recording ended at a resize to {w}x{h}: {e}");
        }
        self.recorder.is_some()
    }

    /// Hand one read-back frame to every CPU-path output, the recorder last.
    fn deliver(&mut self, _data: Vec<u8>, _width: u32, _height: u32) {
        #[cfg(feature = "ndi")]
        if let Some(ref mut sender) = self.ndi_output
            && let Err(e) = sender.submit_frame(&_data, _width, _height)
        {
            log::error!("NDI output error: {}", e);
        }

        #[cfg(target_os = "windows")]
        if let Some(ref mut spout) = self.spout_output
            && let Err(e) = spout.submit_bytes(&_data, _width, _height)
        {
            log::error!("Spout output error: {}", e);
        }

        #[cfg(target_os = "linux")]
        if let Some(ref mut v4l2) = self.v4l2_output
            && let Err(e) = v4l2.send_frame(&_data, _width, _height)
        {
            log::error!("V4L2 output error: {}", e);
        }

        #[cfg(feature = "led")]
        if let Some(ref led) = self.led_output {
            led.submit(&_data, _width, _height);
        }

        // Last, so the others have had their look: the recorder takes
        // the buffer itself rather than copying it.
        // A frame of another size: the output has resized (frames still in
        // flight at the old size came first, and went into the take). Finish
        // the take now, so its audio stops with its video, and carry on in
        // the next once the new size settles.
        // A take with no frames yet is getting ones from before it started,
        // left in the readback pool by the last take: it skips those, unless
        // they keep coming, which makes it a resize too.
        let size = (_width, _height);
        match self
            .recorder
            .as_ref()
            .map(|r| (r.size() == size, r.frames() > 0))
        {
            Some((true, _)) => self.resized = None,
            Some((false, false)) if !self.settled_at(size) => return,
            Some((false, _)) => {
                if let Some(rec) = self.recorder.take() {
                    rec.finish_in_background();
                }
            }
            None => {}
        }
        if self.recorder.is_none() && self.take.is_some() && !self.carry_on_at(size) {
            return;
        }
        if let Some(ref mut rec) = self.recorder
            && !rec.encode_frame(_data)
        {
            log::warn!("[OutputManager] recorder encode failed — stopping");
            self.stop_recording();
        }
    }

    /// Submit frame to all active outputs.
    ///
    /// GPU-path outputs (Syphon, Spout) receive the texture directly.
    /// CPU-path outputs (NDI, V4L2) use the async readback pool — the
    /// render thread never blocks waiting for a GPU→CPU copy.
    pub fn submit_frame(
        &mut self,
        texture: &wgpu::Texture,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) {
        self.frame_count += 1;

        // CPU-path outputs: hand on every finished readback, then submit a
        // copy of this frame.
        if self.needs_readback() {
            // Non-blocking poll to nudge the GPU, so earlier frames' map_async
            // calls complete before we look.
            device.poll(wgpu::PollType::Poll).ok();

            // Refill buffers the recorder has finished with, rather than
            // allocating a frame's worth every frame.
            let recorder = &mut self.recorder;
            let frames = self
                .readback_pool
                .harvest_ready(|| recorder.as_mut().and_then(|rec| rec.reclaim()));
            for (data, width, height) in frames {
                self.deliver(data, width, height);
            }

            // A recording keeps every frame: with every slot in flight, wait
            // for the oldest rather than overwrite it. Live outputs would
            // rather drop a late frame than hold the render up.
            if self.recorder.is_some() {
                let spare = self.recorder.as_mut().and_then(|rec| rec.reclaim());
                if let Some((data, width, height)) = self.readback_pool.wait_oldest(device, spare) {
                    self.deliver(data, width, height);
                }
            }

            // Submit a non-blocking copy for *this* frame.
            self.readback_pool.submit_copy(texture, device, queue);
        }

        // Syphon output (zero-copy on macOS)
        #[cfg(target_os = "macos")]
        if let Some(ref mut syphon) = self.syphon_output
            && let Err(e) = syphon.submit_frame(texture, device, queue)
        {
            log::error!("Syphon output error: {}", e);
        }

        // Note: Spout is now fed from the readback pool above (CPU path),
        // not directly from the GPU texture.
    }

    /// Check if NDI is active
    #[cfg(feature = "ndi")]
    pub fn is_ndi_active(&self) -> bool {
        self.ndi_output.is_some()
    }

    /// Whether NDI output is active (always false; NDI feature disabled).
    #[cfg(not(feature = "ndi"))]
    pub fn is_ndi_active(&self) -> bool {
        false
    }

    /// Check if Syphon is active (macOS only)
    #[cfg(target_os = "macos")]
    pub fn is_syphon_active(&self) -> bool {
        self.syphon_output.is_some()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn is_syphon_active(&self) -> bool {
        false
    }

    /// Shutdown all outputs
    pub fn shutdown(&mut self) {
        self.stop_recording();
        self.stop_ndi();
        #[cfg(target_os = "macos")]
        self.stop_syphon();
        #[cfg(target_os = "windows")]
        self.stop_spout();
        #[cfg(target_os = "linux")]
        self.stop_v4l2();
        self.stop_led();
    }

    /// Drain readback pool (call when GPU device is still alive).
    pub fn drain_readback(&mut self, device: &wgpu::Device) {
        self.readback_pool.drain(device);
    }
}

impl Default for OutputManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for OutputManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// How long frames must keep coming at one new size before the next take
/// starts at it. A window being dragged changes size every frame, and a take
/// per frame would leave a file per frame.
const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// What a take was started with, for [`OutputManager::carry_on_at`].
struct Take {
    path: std::path::PathBuf,
    fps: f32,
    codec: recorder::RecorderCodec,
    audio_device: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stopping must not wait for ffmpeg to finish the file. That wait (its
    /// `+faststart` pass rewrites the whole take) ran on the render thread and
    /// froze every output, for minutes after a long take. Quit still waits:
    /// `wait_for_finishing` returns only once the file is done.
    #[cfg(unix)]
    #[test]
    fn stopping_returns_while_the_file_finishes_and_quit_waits_for_it() {
        let dir = std::env::temp_dir().join(format!("rj-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let done = dir.join("finished");
        // Stands in for ffmpeg: reads its input to the end, takes a moment to
        // write the file's index, then exits.
        let mut child = std::process::Command::new("sh")
            .args(["-c", "cat >/dev/null; sleep 0.2; touch \"$0\""])
            .arg(&done)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut manager = OutputManager::new();
        manager.recorder = Some(recorder::Recorder::stub(
            child,
            &dir.join("take.mp4"),
            (1, 1),
            1,
        ));
        let (stopped_tx, stopped) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            manager.stop_recording();
            let _ = stopped_tx.send(());
        });
        // Never returns while ffmpeg runs, if stopping waits for it.
        let returned = stopped
            .recv_timeout(std::time::Duration::from_secs(10))
            .is_ok();
        drop(stdin);
        assert!(returned, "stopping waited for ffmpeg to exit");
        recorder::wait_for_finishing();
        assert!(done.exists(), "quit returned before the file was finished");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A frame of another size than the take's (the output resized) is never
    /// encoded into it, even with the same byte count: the take finishes, and
    /// recording carries on into the next.
    #[cfg(unix)]
    #[test]
    fn a_resize_finishes_the_take_without_the_new_size_in_it() {
        let dir = std::env::temp_dir().join(format!("rj-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take.mp4");
        let child = std::process::Command::new("true").spawn().unwrap();
        let mut manager = OutputManager::new();
        manager.recorder = Some(recorder::Recorder::stub(child, &path, (2, 2), 1));
        manager.take = Some(Take {
            path,
            fps: 60.0,
            codec: recorder::RecorderCodec::H264,
            audio_device: None,
        });
        // The stub has no writer: a frame that reaches it ends the recording.
        manager.deliver(vec![0; 16], 1, 4);
        assert!(manager.recorder.is_none(), "the take outlived the resize");
        assert!(manager.is_recording(), "a new-size frame reached the take");
        manager.stop_recording();
        assert!(!manager.is_recording());
        recorder::wait_for_finishing();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A take that hasn't had a frame yet skips frames of another size: ones
    /// left in the readback pool from before it started (REC, STOP, resize,
    /// REC). They don't end it.
    #[cfg(unix)]
    #[test]
    fn a_new_take_skips_frames_left_from_the_last() {
        let dir = std::env::temp_dir().join(format!("rj-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = std::process::Command::new("true").spawn().unwrap();
        let mut manager = OutputManager::new();
        let stub = recorder::Recorder::stub(child, &dir.join("take.mp4"), (2, 2), 0);
        manager.recorder = Some(stub);
        manager.deliver(vec![0; 4], 1, 1);
        manager.deliver(vec![0; 4], 1, 1);
        assert!(
            manager.recorder.is_some(),
            "a frame from the last take ended this one"
        );
        manager.stop_recording();
        recorder::wait_for_finishing();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After a resize the next take starts at the new size, in the next file,
    /// once the size has held for a moment: a drag (a new size every frame)
    /// or two quick frames of one size start none. Needs ffmpeg; skipped
    /// where there's none.
    #[test]
    fn a_resize_carries_on_in_a_new_file_once_it_settles() {
        let ffmpeg = crate::ffmpeg_tool("ffmpeg");
        if std::process::Command::new(&ffmpeg)
            .arg("-version")
            .output()
            .is_err()
        {
            eprintln!("no ffmpeg, skipping the resize test");
            return;
        }
        let dir = std::env::temp_dir().join(format!("rj-resize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut manager = OutputManager::new();
        let codec = recorder::RecorderCodec::H264;
        manager
            .start_recording(&dir.join("take.mp4"), 16, 16, 30.0, codec, None)
            .unwrap();
        let frame = |s: u32| vec![0u8; (s * s * 4) as usize];
        let size = |m: &OutputManager| m.recorder.as_ref().map(|r| r.size());
        manager.deliver(frame(16), 16, 16);
        for s in [20, 24, 28, 32, 32] {
            manager.deliver(frame(s), s, s);
        }
        assert_eq!(size(&manager), None, "a drag started a take");
        assert!(
            manager.is_recording(),
            "the recording stopped at the resize"
        );
        std::thread::sleep(RESIZE_SETTLE + std::time::Duration::from_millis(50));
        manager.deliver(frame(32), 32, 32);
        assert_eq!(
            size(&manager),
            Some((32, 32)),
            "the recording didn't carry on"
        );
        manager.stop_recording();
        recorder::wait_for_finishing();
        assert!(dir.join("take.mp4").exists(), "the first take was lost");
        assert!(dir.join("take-2.mp4").exists(), "no second file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        pollster::block_on(async {
            let instance =
                wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions::default())
                .await
                .ok()?;
            adapter
                .request_device(&wgpu::DeviceDescriptor::default())
                .await
                .ok()
        })
    }

    /// The GPU is left to run behind (never polled except when the pool
    /// waits), as with no window presenting: a recording still gets every
    /// frame, in order. Two slots that overwrite a late copy lost most of them.
    #[test]
    fn a_recording_keeps_every_frame_when_the_gpu_runs_behind() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU adapter — skipping");
            return;
        };
        let size = wgpu::Extent3d {
            width: 64,
            height: 4,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("readback test"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut pool = ReadbackPool::new();
        let mut got = Vec::new();
        for frame in 0..10u8 {
            queue.write_texture(
                texture.as_image_copy(),
                &vec![frame; 64 * 4 * 4],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(64 * 4),
                    rows_per_image: Some(4),
                },
                size,
            );
            got.extend(
                pool.harvest_ready(|| None)
                    .into_iter()
                    .map(|(data, ..)| data[0]),
            );
            got.extend(pool.wait_oldest(&device, None).map(|(data, ..)| data[0]));
            pool.submit_copy(&texture, &device, &queue);
        }
        // The last few are still in flight: let them land.
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(5)),
            })
            .ok();
        got.extend(
            pool.harvest_ready(|| None)
                .into_iter()
                .map(|(data, ..)| data[0]),
        );
        assert_eq!(got, (0..10).collect::<Vec<u8>>());
    }
}
