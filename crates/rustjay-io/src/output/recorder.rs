//! Disk recorder — encode frames to video files via ffmpeg subprocess.
//!
//! Spawns an ffmpeg process and pipes raw BGRA frames to its stdin.
//! This avoids linking against encoder libraries and gives us access to
//! every codec ffmpeg supports (H.264, H.265, AV1, ProRes, etc.).
//!
//! HAP Q encode is handled separately via the local `hap-rs` workspace.

use crossbeam::channel::{Receiver, Sender, TrySendError};
use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Frames the writer thread may be behind before the render thread starts
/// dropping them. A little slack absorbs an encoder hiccup; more would only
/// delay the drop while hoarding frames.
const QUEUE_FRAMES: usize = 3;

/// For a take's first second the queue may hold [`STARTUP_QUEUE_FRAMES`]:
/// ffmpeg reads nothing until its encoder is open (VideoToolbox takes longer
/// than [`QUEUE_FRAMES`] last at 60 fps), so every take lost its first frames.
/// The render thread still never waits.
/// ponytail: the slack costs memory while it fills, ~400 MB at 4K; a smaller
/// first-frame buffer (or pre-opening the encoder) if that ever bites.
const STARTUP_GRACE: Duration = Duration::from_secs(1);
const STARTUP_QUEUE_FRAMES: usize = 12;

/// Target codec for the recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderCodec {
    /// H.264 / AVC (libx264).
    H264,
    /// H.265 / HEVC (libx265).
    H265,
    /// AV1 (libsvtav1).
    AV1,
    /// Apple ProRes 422 (prores_ks).
    ProRes422,
}

impl From<rustjay_core::RecorderCodec> for RecorderCodec {
    fn from(c: rustjay_core::RecorderCodec) -> Self {
        match c {
            rustjay_core::RecorderCodec::H264 => Self::H264,
            rustjay_core::RecorderCodec::H265 => Self::H265,
            rustjay_core::RecorderCodec::AV1 => Self::AV1,
            rustjay_core::RecorderCodec::ProRes422 => Self::ProRes422,
        }
    }
}

impl RecorderCodec {
    /// File extension for this codec.
    pub fn extension(&self) -> &'static str {
        match self {
            RecorderCodec::H264 => "mp4",
            RecorderCodec::H265 => "mp4",
            RecorderCodec::AV1 => "mp4",
            RecorderCodec::ProRes422 => "mov",
        }
    }

    fn ffmpeg_args(&self) -> Vec<&'static str> {
        match self {
            RecorderCodec::H264 => vec![
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-crf",
                "23",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ],
            RecorderCodec::H265 => vec![
                "-c:v",
                "libx265",
                "-preset",
                "fast",
                "-crf",
                "28",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ],
            RecorderCodec::AV1 => vec![
                "-c:v",
                "libsvtav1",
                "-preset",
                "8",
                "-crf",
                "30",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ],
            RecorderCodec::ProRes422 => vec![
                "-c:v",
                "prores_ks",
                "-profile:v",
                "2", // 0=Proxy,1=LT,2=Normal,3=HQ
                "-pix_fmt",
                "yuv422p10le",
            ],
        }
    }

    /// On macOS, H.264 and H.265 through Apple's hardware encoder, when this
    /// ffmpeg has it: libx264 at `fast` encodes busy 4K at about 15 fps on an
    /// Apple Silicon Mac, VideoToolbox H.264 at about 64 and H.265 at about
    /// 110, and they leave the CPU to the show. Their quality is set by
    /// bitrate rather than CRF, so it scales with the frame. Software
    /// encoding is allowed, so a Mac without the hardware still records.
    fn videotoolbox_args(&self, width: u32, height: u32, fps: f32) -> Option<Vec<String>> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let (encoder, bits_per_pixel, tag) = match self {
            RecorderCodec::H264 => ("h264_videotoolbox", 0.1, None),
            RecorderCodec::H265 => ("hevc_videotoolbox", 0.06, Some("hvc1")),
            _ => return None,
        };
        if !ffmpeg_has_encoder(encoder) {
            return None;
        }
        let kbps = (f64::from(width) * f64::from(height) * f64::from(fps) * bits_per_pixel
            / 1000.0)
            .round();
        let mut args: Vec<String> = [
            "-c:v",
            encoder,
            "-b:v",
            &format!("{kbps}k"),
            "-realtime",
            "1",
            "-allow_sw",
            "1",
            "-pix_fmt",
            "nv12",
            "-movflags",
            "+faststart",
        ]
        .map(String::from)
        .into();
        if let Some(tag) = tag {
            // So QuickTime plays it.
            args.extend(["-tag:v".into(), tag.into()]);
        }
        Some(args)
    }
}

/// Whether the ffmpeg recordings use lists `encoder`. Asked once.
fn ffmpeg_has_encoder(encoder: &str) -> bool {
    static ENCODERS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ENCODERS
        .get_or_init(|| {
            Command::new(crate::ffmpeg_tool("ffmpeg"))
                .args(["-hide_banner", "-encoders"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
                .unwrap_or_default()
        })
        .split_whitespace()
        .any(|word| word == encoder)
}

/// Active disk recorder.
pub struct Recorder {
    /// ffmpeg child process.
    child: Option<Child>,
    /// Frames queued for the writer thread. Dropped by [`Recorder::finish`]
    /// to tell it to drain and close the pipe.
    frames: Option<Sender<Vec<u8>>>,
    /// Buffers the writer hands back, so recording doesn't allocate a frame's
    /// worth of memory every frame.
    spare: Receiver<Vec<u8>>,
    /// A buffer kept back when the queue was full, rather than freeing it.
    stash: Option<Vec<u8>>,
    /// Owns the pipe into ffmpeg; see [`Recorder::encode_frame`].
    writer: Option<JoinHandle<()>>,
    /// Set by the writer once the pipe has closed.
    failed: Arc<AtomicBool>,
    /// Frames dropped because the encoder was behind.
    dropped: Arc<AtomicU64>,
    width: u32,
    height: u32,
    _fps: f32,
    frame_count: u64,
    /// Until then the queue may hold [`STARTUP_QUEUE_FRAMES`].
    startup_until: Instant,
    /// Live audio recording alongside, muxed in on [`Recorder::finish`].
    audio: Option<AudioCapture>,
    /// Where the video encoder writes — a sidecar when there's audio to mux.
    video_path: std::path::PathBuf,
    /// Where the finished recording belongs.
    final_path: std::path::PathBuf,
    /// Holds `final_path` (and its sidecars) until the take is finished.
    _claim: Claim,
}

/// Final paths of the recordings still recording or finishing.
static CLAIMED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// A recording's hold on its file names, released when dropped.
struct Claim(std::path::PathBuf);

impl Claim {
    /// `path`, or `<stem>-2.<ext>`, `-3`, …: the first whose file and sidecars
    /// aren't on disk and that no live recording holds.
    fn new(path: &Path, video_ext: &str) -> Self {
        let mut claimed = CLAIMED.lock().unwrap_or_else(|e| e.into_inner());
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let ext = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()));
        let ext = ext.unwrap_or_default();
        let mut n = 1;
        loop {
            let candidate = match n {
                1 => path.to_path_buf(),
                n => path.with_file_name(format!("{stem}-{n}{ext}")),
            };
            let taken = claimed.contains(&candidate)
                || candidate.exists()
                || sidecar(&candidate, "video", video_ext).exists()
                || sidecar(&candidate, "audio", "m4a").exists();
            if !taken {
                if n > 1 {
                    log::warn!(
                        "[Recorder] {} is taken — recording to {} instead",
                        path.display(),
                        candidate.display()
                    );
                }
                claimed.push(candidate.clone());
                return Self(candidate);
            }
            n += 1;
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claimed = CLAIMED.lock().unwrap_or_else(|e| e.into_inner());
        claimed.retain(|p| *p != self.0);
    }
}

/// Queue a frame for the writer, or hand it back to be counted as dropped
/// when the queue is full: [`QUEUE_FRAMES`] once a take is under way, more
/// before `startup_until`.
fn hand_over(
    frames: &Sender<Vec<u8>>,
    frame: Vec<u8>,
    startup_until: Instant,
) -> Result<(), TrySendError<Vec<u8>>> {
    if frames.len() >= QUEUE_FRAMES && Instant::now() >= startup_until {
        return Err(TrySendError::Full(frame));
    }
    frames.try_send(frame)
}

/// The frame colour a take is tagged with: BT.709 primaries and matrix,
/// limited range, sRGB transfer.
const BT709_SRGB: &str =
    "setparams=color_primaries=bt709:color_trc=iec61966-2-1:colorspace=bt709:range=tv";

impl Recorder {
    /// Start recording to `path`.
    ///
    /// Overwrites existing files.
    /// `audio_device` captures live audio into the same file: an AVFoundation
    /// index on macOS, a PulseAudio source on Linux, a DirectShow device name
    /// on Windows (see [`list_audio_devices`]).
    pub fn start(
        path: &Path,
        width: u32,
        height: u32,
        fps: f32,
        codec: RecorderCodec,
        audio_device: Option<&str>,
    ) -> anyhow::Result<Self> {
        // ProRes has no mp4 tag: the mp4 muxer takes the args, writes nothing and
        // leaves a 0-byte file behind. Steer it into a container that holds it.
        let mov;
        let path = if codec == RecorderCodec::ProRes422
            && path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                != Some("mov".into())
        {
            mov = path.with_extension("mov");
            log::warn!(
                "[Recorder] {} can't hold ProRes — recording to {} instead",
                path.display(),
                mov.display()
            );
            mov.as_path()
        } else {
            path
        };

        // A take never writes over another: neither one on disk nor one still
        // recording or finishing under this name (a restart within the second
        // the name was stamped with).
        let claim = Claim::new(path, codec.extension());
        let claimed = claim.0.clone();
        let path = claimed.as_path();

        let mut cmd = Command::new(crate::ffmpeg_tool("ffmpeg"));
        cmd.arg("-y") // overwrite
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("bgra")
            .arg("-s")
            .arg(format!("{}x{}", width, height))
            // Stamp frames with their arrival time (no input `-r`, which would
            // override it) and conform to CFR on the way out: if the app renders
            // below `fps`, ffmpeg pads instead of letting the video timeline run
            // short of real time and drift away from the real-time audio.
            .arg("-use_wallclock_as_timestamps")
            .arg("1")
            .arg("-i")
            .arg("-"); // stdin

        // Audio records to its own file and is muxed in at the end — see
        // [`AudioCapture`] for why it can't just be this encoder's second input.
        let audio = match audio_device {
            Some(dev) => match AudioCapture::start(dev, path) {
                Ok(a) => Some(a),
                Err(e) => {
                    log::error!("[Recorder] audio capture failed ({e}) — recording silent");
                    None
                }
            },
            None => None,
        };

        // With audio, the encoder writes a sidecar the mux pass consumes.
        let video_path = match audio {
            Some(_) => sidecar(path, "video", codec.extension()),
            None => path.to_path_buf(),
        };

        match codec.videotoolbox_args(width, height, fps) {
            Some(args) => {
                log::info!("[Recorder] encoding with VideoToolbox: {}", args[1]);
                cmd.args(args);
            }
            None => {
                cmd.args(codec.ffmpeg_args());
            }
        }
        // BT.709, converted to and tagged, for every codec: ffmpeg's default is
        // BT.601 left untagged, and players decode untagged HD as BT.709, so a
        // take played back with magentas paler and darks greyer than live
        // (kovvbojAV/kovvboj#67). The frames are sRGB, so that's the transfer.
        // Tagged on the frames too: ffmpeg 7 on takes a stream's colour from
        // its frames over these options.
        cmd.args([
            "-vf",
            &format!("scale=out_color_matrix=bt709:out_range=tv,{BT709_SRGB}"),
        ])
        .args(["-colorspace", "bt709", "-color_primaries", "bt709"])
        .args(["-color_trc", "iec61966-2-1", "-color_range", "tv"]);
        cmd.args(["-fps_mode", "cfr", "-r"])
            .arg(format!("{}", fps))
            .arg("-an");

        cmd.arg(&video_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("Failed to open ffmpeg stdin"))?;

        log_stderr(&mut child, "ffmpeg");

        // The pipe write is what used to cost the show its framerate: ~8 MB a
        // frame at 1080p, blocking the render thread whenever ffmpeg fell
        // behind. It lives on this thread now; the render thread only hands a
        // buffer over, and the writer hands it back for reuse.
        let (frames_tx, frames_rx) = crossbeam::channel::bounded::<Vec<u8>>(STARTUP_QUEUE_FRAMES);
        let (spare_tx, spare) = crossbeam::channel::bounded::<Vec<u8>>(QUEUE_FRAMES + 1);
        let failed = Arc::new(AtomicBool::new(false));
        let writer_failed = Arc::clone(&failed);
        let writer = std::thread::Builder::new()
            .name("recorder-writer".into())
            .spawn(move || {
                // Ends once the sender drops, having drained what was queued.
                for frame in frames_rx {
                    if stdin.write_all(&frame).is_err() {
                        log::warn!("[Recorder] ffmpeg stdin closed");
                        writer_failed.store(true, Ordering::Relaxed);
                        break;
                    }
                    let _ = spare_tx.try_send(frame);
                }
                // Closing the pipe is what tells ffmpeg to finish the file.
                drop(stdin);
            })?;

        log::info!(
            "[Recorder] started {} {}x{} @ {:.2} fps{} → {}",
            codec.extension(),
            width,
            height,
            fps,
            if audio.is_some() { " + audio" } else { "" },
            path.display()
        );

        Ok(Self {
            child: Some(child),
            frames: Some(frames_tx),
            spare,
            stash: None,
            writer: Some(writer),
            failed,
            dropped: Arc::new(AtomicU64::new(0)),
            width,
            height,
            _fps: fps,
            frame_count: 0,
            startup_until: Instant::now() + STARTUP_GRACE,
            audio,
            video_path,
            final_path: path.to_path_buf(),
            _claim: claim,
        })
    }

    /// A buffer the writer has finished with, to refill instead of allocating
    /// — see [`Self::encode_frame`], which takes the frame by value.
    pub fn reclaim(&mut self) -> Option<Vec<u8>> {
        self.stash.take().or_else(|| self.spare.try_recv().ok())
    }

    /// The frame size this take encodes.
    #[cfg(test)]
    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Queue one BGRA frame for the writer thread.
    ///
    /// `frame` must be `width * height * 4` bytes in BGRA order, and is taken
    /// by value: at 2560×1440 a copy here cost 6% of the render thread.
    /// Returns `false` once the ffmpeg pipe has closed.
    ///
    /// Never blocks. When the encoder is behind, the frame is dropped and
    /// counted rather than the render thread waiting on it: the show keeps its
    /// framerate, and ffmpeg pads the gap from the wallclock timestamps. A
    /// take's first second has more room, while ffmpeg opens its encoder.
    pub fn encode_frame(&mut self, frame: Vec<u8>) -> bool {
        // A frame of another size is one still in flight from before the
        // output resized: skip it, counted, rather than end the take.
        if frame.len() != (self.width * self.height * 4) as usize {
            let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                log::warn!(
                    "[Recorder] skipped a {}-byte frame, not {}x{} — {dropped} frame(s) dropped",
                    frame.len(),
                    self.width,
                    self.height
                );
            }
            return true;
        }
        if self.failed.load(Ordering::Relaxed) {
            return false;
        }
        let Some(frames) = self.frames.as_ref() else {
            return false;
        };

        match hand_over(frames, frame, self.startup_until) {
            Ok(()) => {
                self.frame_count += 1;
                true
            }
            Err(TrySendError::Full(buffer)) => {
                let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                // Every drop is one log line too many at 60 fps; powers of two
                // say it is happening and roughly how much.
                if dropped.is_power_of_two() {
                    log::warn!("[Recorder] encoder behind — {dropped} frame(s) dropped");
                }
                self.stash = Some(buffer);
                true
            }
            Err(TrySendError::Disconnected(_)) => {
                self.failed.store(true, Ordering::Relaxed);
                false
            }
        }
    }

    /// Finish encoding and wait for ffmpeg to exit.
    ///
    /// With audio, the two sidecars are muxed into the final file by a detached
    /// ffmpeg — a stream copy, but a long ProRes take is many GB, so it runs in
    /// the background and logs when the file is ready.
    pub fn finish(mut self) -> anyhow::Result<()> {
        // Stop both sources back to back so their tails line up — `mux` trims
        // the audio's head by however much longer it ran.
        let mut audio = self.audio.take();
        if let Some(ref mut a) = audio {
            a.stop();
        }
        // Close the queue, then let the writer drain what is left and close
        // the pipe — the tail of the take is still in flight.
        drop(self.frames.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let status = self.child.take().unwrap().wait()?;
        let dropped = self.dropped.load(Ordering::Relaxed);
        if dropped > 0 {
            log::warn!(
                "[Recorder] {dropped} frame(s) dropped while encoding — ffmpeg repeated the frame before each gap"
            );
        }
        let audio_path = audio.and_then(AudioCapture::wait);
        if !status.success() {
            return Err(anyhow::anyhow!("ffmpeg exited with status: {}", status));
        }
        if self.frame_count == 0 {
            log::warn!(
                "[Recorder] finished with 0 frames — nothing was rendered to the \
                 output while recording, so the file is empty"
            );
        }
        log::info!("[Recorder] finished — {} frames encoded", self.frame_count);

        match audio_path {
            Some(audio) => mux(&self.video_path, &audio, &self.final_path),
            None => Ok(()),
        }
    }
}

/// Recordings still finishing, each on its own thread: draining the queue,
/// ffmpeg's `+faststart` pass (which rewrites the whole file) and the audio
/// mux's probes. Quit joins them through [`wait_for_finishing`].
static FINISHING: std::sync::Mutex<Vec<JoinHandle<()>>> = std::sync::Mutex::new(Vec::new());

impl Recorder {
    /// Stop now and finish the file in the background, so the caller (the
    /// render thread) never waits for it.
    pub fn finish_in_background(self) {
        let finish = |rec: Recorder| {
            if let Err(e) = rec.finish() {
                log::warn!("[Recorder] finish failed: {e}");
            }
        };
        // Held outside the thread, so a failed spawn can still finish it here.
        let slot = Arc::new(std::sync::Mutex::new(Some(self)));
        let theirs = slot.clone();
        let spawned = std::thread::Builder::new()
            .name("recorder-finish".into())
            .spawn(move || {
                let rec = theirs.lock().unwrap_or_else(|e| e.into_inner()).take();
                rec.map(finish);
            });
        match spawned {
            Ok(handle) => {
                let mut finishing = FINISHING.lock().unwrap_or_else(|e| e.into_inner());
                finishing.retain(|h| !h.is_finished());
                finishing.push(handle);
            }
            Err(e) => {
                log::warn!("[Recorder] no thread to finish on ({e}); finishing here");
                let rec = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                rec.map(finish);
            }
        }
    }
}

/// Block until every recording stopped so far is a finished file. For quit:
/// exiting first would cut a take's tail and its audio mux.
pub fn wait_for_finishing() {
    let finishing = std::mem::take(&mut *FINISHING.lock().unwrap_or_else(|e| e.into_inner()));
    if !finishing.is_empty() {
        log::warn!(
            "[Recorder] waiting for {} recording(s) to finish",
            finishing.len()
        );
    }
    for handle in finishing {
        let _ = handle.join();
    }
}

/// Length of a media file in seconds, or 0 if ffprobe can't say.
fn duration(path: &Path) -> f64 {
    Command::new(crate::ffmpeg_tool("ffprobe"))
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0.0)
}

/// `<stem>.<tag>.<ext>` beside `path` — the temporary halves of a recording.
fn sidecar(path: &Path, tag: &str, ext: &str) -> std::path::PathBuf {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    path.with_file_name(format!("{stem}.{tag}.{ext}"))
}

/// Combine the video and audio sidecars into `out`, then delete them.
///
/// Waits for it: a stream copy still rewrites every byte, minutes for a long
/// ProRes take, but `finish` runs off the render thread and quit waits for it.
fn mux(video: &Path, audio: &Path, out: &Path) -> anyhow::Result<()> {
    // Capture opens before the first frame arrives, so the audio runs long at
    // the head — both were stopped together, so the excess is exactly the lead.
    let lead = duration(audio) - duration(video);
    let mut cmd = Command::new(crate::ffmpeg_tool("ffmpeg"));
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if lead > 0.02 {
        log::info!("[Recorder] trimming {:.2}s of audio lead-in", lead);
        cmd.arg("-ss").arg(format!("{lead:.3}"));
    }
    let mut child = cmd
        .arg("-i")
        .arg(audio)
        .arg("-i")
        .arg(video)
        // Audio is input #0 so `-ss` applies to it; keep video as stream #0 out.
        .args(["-map", "1:v", "-map", "0:a", "-c", "copy"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    log_stderr(&mut child, "ffmpeg-mux");

    log::info!("[Recorder] muxing audio + video → {}", out.display());
    match child.wait() {
        Ok(s) if s.success() => {
            let _ = std::fs::remove_file(video);
            let _ = std::fs::remove_file(audio);
            log::info!("[Recorder] {} is ready", out.display());
        }
        // Keep the halves on failure — they're the recording.
        Ok(s) => log::error!(
            "[Recorder] mux failed ({s}); the takes are still at {} and {}",
            video.display(),
            audio.display()
        ),
        Err(e) => log::error!("[Recorder] mux wait failed: {e}"),
    }
    Ok(())
}

/// Pipe a child's stderr into the log — ffmpeg's own errors are the only clue
/// when a recording comes out empty.
fn log_stderr(child: &mut Child, tag: &'static str) {
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                log::warn!("[{}] {}", tag, line);
            }
        });
    }
}

/// Live audio capture: cpal reads the device, a sidecar ffmpeg encodes the PCM,
/// and [`mux`] folds it into the video on stop.
///
/// Two things forced this shape. It can't be the video encoder's second input:
/// ffmpeg keeps its inputs in timestamp sync, and a capture device's clock (mach
/// uptime on macOS) starts tens of thousands of seconds ahead of the frame
/// pipe's, so it throttles the device reads to nothing. And the capture can't be
/// ffmpeg's either — its avfoundation input drops roughly 11% of samples on
/// every device here (10s of wall clock comes back as 8.9s of audio), which is
/// what makes a recording sound fast and chopped up. cpal loses 0.1%.
struct AudioCapture {
    /// ffmpeg encoding PCM from its stdin into the sidecar file.
    child: Child,
    /// Set to stop the capture thread, which drops the cpal stream.
    stop: Arc<AtomicBool>,
    /// Capture and writer threads, joined on [`Self::wait`].
    threads: Vec<std::thread::JoinHandle<()>>,
    path: std::path::PathBuf,
}

impl AudioCapture {
    fn start(device: &str, near: &Path) -> anyhow::Result<Self> {
        use cpal::traits::{DeviceTrait, HostTrait};

        let host = cpal::default_host();
        let dev = host
            .input_devices()?
            .find(|d| d.description().map(|x| x.name() == device).unwrap_or(false))
            .ok_or_else(|| anyhow::anyhow!("audio device '{device}' not found"))?;
        let config = dev.default_input_config()?;
        let (rate, channels, format) = (
            config.sample_rate(),
            config.channels(),
            config.sample_format(),
        );

        let path = sidecar(near, "audio", "m4a");
        let mut child = Command::new(crate::ffmpeg_tool("ffmpeg"))
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "f32le",
                "-ar",
            ])
            .arg(rate.to_string())
            .arg("-ac")
            .arg(channels.to_string())
            .args(["-i", "-", "-c:a", "aac", "-b:a", "192k"])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        log_stderr(&mut child, "ffmpeg-audio");
        let mut stdin = child.stdin.take();

        // Bounded: the cpal callback must never block, so a stalled encoder
        // costs samples rather than the audio thread.
        let (tx, rx) = crossbeam::channel::bounded::<Vec<f32>>(64);
        let stop = Arc::new(AtomicBool::new(false));

        // cpal streams aren't Send, so the stream lives and dies on its own thread.
        let capture_stop = Arc::clone(&stop);
        let capture = std::thread::spawn(move || {
            use cpal::traits::StreamTrait;
            let err = |e| log::error!("[Recorder] audio stream error: {e}");
            let cfg: cpal::StreamConfig = config.into();
            let stream = match format {
                cpal::SampleFormat::F32 => {
                    let tx = tx.clone();
                    dev.build_input_stream(
                        cfg,
                        move |d: &[f32], _: &_| send(&tx, d.to_vec()),
                        err,
                        None,
                    )
                }
                cpal::SampleFormat::I16 => {
                    let tx = tx.clone();
                    dev.build_input_stream(
                        cfg,
                        move |d: &[i16], _: &_| {
                            send(&tx, d.iter().map(|s| *s as f32 / 32768.0).collect())
                        },
                        err,
                        None,
                    )
                }
                other => {
                    log::error!("[Recorder] unsupported audio sample format {other:?}");
                    return;
                }
            };
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    log::error!("[Recorder] cannot open audio stream: {e}");
                    return;
                }
            };
            if let Err(e) = stream.play() {
                log::error!("[Recorder] cannot start audio stream: {e}");
                return;
            }
            while !capture_stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            drop(stream);
        });

        // Dropping stdin at the end of this thread is what makes ffmpeg finalise.
        let writer = std::thread::spawn(move || {
            while let Ok(buf) = rx.recv() {
                if let Some(ref mut w) = stdin
                    && w.write_all(bytemuck::cast_slice(&buf)).is_err()
                {
                    log::warn!("[Recorder] audio encoder pipe closed");
                    break;
                }
            }
            drop(stdin.take());
        });

        log::info!("[Recorder] capturing audio from '{device}' ({rate} Hz, {channels} ch)");
        Ok(Self {
            child,
            stop,
            threads: vec![capture, writer],
            path,
        })
    }

    /// Stop capturing. Paired with [`Self::wait`] so the video pipe can close at
    /// the same moment — their tails are what the trim aligns to.
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Wait for the file to be finalised, returning it if it holds anything.
    fn wait(mut self) -> Option<std::path::PathBuf> {
        self.stop();
        for t in std::mem::take(&mut self.threads) {
            let _ = t.join();
        }
        if let Err(e) = self.child.wait() {
            log::warn!("[Recorder] audio encoder wait failed: {e}");
        }
        match std::fs::metadata(&self.path) {
            Ok(m) if m.len() > 0 => Some(std::mem::take(&mut self.path)),
            _ => {
                log::warn!("[Recorder] audio capture produced nothing");
                None
            }
        }
    }
}

/// Hand a callback's samples to the writer, dropping them if it has fallen
/// behind — blocking here would stall the audio thread.
fn send(tx: &crossbeam::channel::Sender<Vec<f32>>, buf: Vec<f32>) {
    if tx.try_send(buf).is_err() {
        log::warn!("[Recorder] audio buffer overrun — encoder is behind");
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        // Only reached when `wait` wasn't called (an aborted recording).
        self.stop();
        for t in std::mem::take(&mut self.threads) {
            let _ = t.join();
        }
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Audio capture devices, as `(device, label)` where `device` is what
/// [`Recorder::start`] takes as `audio_device` — the same names the engine's
/// audio modulation lists.
pub fn list_audio_devices() -> Vec<(String, String)> {
    use cpal::traits::{DeviceTrait, HostTrait};
    match cpal::default_host().input_devices() {
        Ok(devices) => devices
            .filter_map(|d| d.description().ok().map(|x| x.name().to_string()))
            .map(|name| (name.clone(), name))
            .collect(),
        Err(e) => {
            log::warn!("[Recorder] cannot list audio devices: {e}");
            Vec::new()
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // If not explicitly finished, kill ffmpeg to avoid zombies.
        if let Some(ref mut child) = self.child {
            let _ = child.kill();
        }
    }
}

// Only the Unix test (which runs `sh` as ffmpeg) uses it.
#[cfg(all(test, unix))]
impl Recorder {
    /// A recorder around `child` alone (no writer, no audio), standing in
    /// for ffmpeg in tests.
    pub(crate) fn stub(child: Child, path: &Path) -> Self {
        let (_spare_tx, spare) = crossbeam::channel::bounded(1);
        Self {
            child: Some(child),
            frames: None,
            spare,
            stash: None,
            writer: None,
            failed: Arc::default(),
            dropped: Arc::default(),
            width: 1,
            height: 1,
            _fps: 60.0,
            frame_count: 1,
            startup_until: Instant::now(),
            audio: None,
            video_path: path.to_path_buf(),
            final_path: path.to_path_buf(),
            _claim: Claim::new(path, "mp4"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bug (kovvbojAV/kovvboj#67): frames went to YUV through ffmpeg's
    /// default BT.601 matrix into an untagged file, and players decode
    /// untagged HD as BT.709, so a take played back with magentas paler and
    /// darks greyer than live. A take now decodes, as a player decodes it (by
    /// its tags, or BT.709 without), to the colour it was sent. Needs ffmpeg;
    /// skipped where there's none.
    #[test]
    fn a_take_plays_back_in_the_colour_it_was_sent() {
        let ffmpeg = crate::ffmpeg_tool("ffmpeg");
        if Command::new(&ffmpeg).arg("-version").output().is_err() {
            eprintln!("no ffmpeg, skipping the recording colour test");
            return;
        }
        let dir = std::env::temp_dir().join(format!("rj-colour-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("colour.mp4");
        let (width, height) = (1920, 1080);
        let mut take = Recorder::start(&path, width, height, 30.0, RecorderCodec::H264, None)
            .expect("ffmpeg starts");
        // Magenta, which BT.601 read as BT.709 turns to (233, 66, 204).
        let magenta = [200u8, 40, 220, 255]; // BGRA of (220, 40, 200)
        for _ in 0..10 {
            take.encode_frame(magenta.repeat((width * height) as usize));
            std::thread::sleep(std::time::Duration::from_millis(33));
        }
        take.finish().expect("the take finishes");
        let tag = |entry: &str| {
            let out = Command::new(crate::ffmpeg_tool("ffprobe"))
                .args(["-v", "error", "-select_streams", "v:0", "-show_entries"])
                .arg(format!("stream={entry}"))
                .args(["-of", "csv=p=0"])
                .arg(&path)
                .output()
                .expect("ffprobe");
            let tag = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!tag.is_empty() && tag != "unknown").then_some(tag)
        };
        assert_eq!(
            tag("color_transfer").as_deref(),
            Some("iec61966-2-1"),
            "tagged as the sRGB frames it holds"
        );
        let matrix = tag("color_space").unwrap_or("bt709".into());
        let range = tag("color_range").unwrap_or("tv".into());
        let decoded = Command::new(&ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&path)
            .arg("-vf")
            .arg(format!(
                "scale=in_color_matrix={matrix}:in_range={range},format=rgb24,crop=2:2:960:540"
            ))
            .args(["-frames:v", "1", "-f", "rawvideo", "-"])
            .output()
            .expect("ffmpeg decodes");
        let _ = std::fs::remove_dir_all(&dir);
        let rgb = &decoded.stdout[..3];
        let off = rgb
            .iter()
            .zip([220u8, 40, 200])
            .map(|(a, b)| a.abs_diff(b))
            .max();
        assert!(off <= Some(4), "sent (220, 40, 200), plays back as {rgb:?}");
    }

    /// A take never gets a name a file on disk, or a live recording, already
    /// has: a restart in the same second used to open the same files with
    /// `-y` while the last take was still finishing them.
    #[test]
    fn a_take_never_gets_a_name_already_in_use() {
        let dir = std::env::temp_dir().join(format!("rj-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take_100.mp4");
        let first = Claim::new(&path, "mp4");
        assert_eq!(first.0, path);
        let second = Claim::new(&path, "mp4");
        assert_eq!(
            second.0,
            dir.join("take_100-2.mp4"),
            "held by a live recording"
        );
        drop(first);
        drop(second);
        std::fs::write(sidecar(&path, "audio", "m4a"), "").unwrap();
        assert_eq!(
            Claim::new(&path, "mp4").0,
            dir.join("take_100-2.mp4"),
            "a sidecar on disk"
        );
        std::fs::remove_file(sidecar(&path, "audio", "m4a")).unwrap();
        assert_eq!(Claim::new(&path, "mp4").0, path, "released and free again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ffmpeg opens its encoder before reading a byte: a writer that starts
    /// draining 150 ms late must not cost the take its first frames.
    #[test]
    fn a_slow_starting_encoder_keeps_the_first_frames() {
        let take = |startup_until: Instant| {
            let (tx, rx) = crossbeam::channel::bounded::<Vec<u8>>(STARTUP_QUEUE_FRAMES);
            let writer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                rx.iter().count()
            });
            let dropped = (0..10)
                .filter(|_| hand_over(&tx, vec![0; 4], startup_until).is_err())
                .count();
            drop(tx);
            (dropped, writer.join().unwrap())
        };
        assert_eq!(take(Instant::now() + STARTUP_GRACE), (0, 10));
        let (dropped, written) = take(Instant::now());
        assert!(dropped > 0, "past the grace a full queue drops");
        assert_eq!(dropped + written, 10);
    }
}
