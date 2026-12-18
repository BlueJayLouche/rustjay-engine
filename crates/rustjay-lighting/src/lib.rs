//! DMX lighting output for rustjay — sACN (E1.31) and Art-Net over UDP.
//!
//! This crate is the **network spine** of the lighting subsystem (design
//! notes: `guide/src/lighting.md` in the repository). It is pure CPU +
//! networking: it knows nothing about
//! wgpu, surfaces, or sampling. Callers build a [`DmxFrame`] (universe → 512
//! channel bytes) and hand it to a [`DmxSender`], which paces transmission on a
//! background thread through a [`DmxTransport`] ([`SacnTransport`] or
//! [`ArtNetTransport`]).
//!
//! ```no_run
//! use rustjay_lighting::{DmxFrame, DmxSender, SacnTransport, Dest};
//!
//! let transport = SacnTransport::new(Dest::Multicast, 100, "kovvboj").unwrap();
//! let sender = DmxSender::spawn(Box::new(transport), 44.0);
//!
//! let mut frame = DmxFrame::new();
//! let u = frame.universe_mut(1);
//! u[0] = 255; // fixture 1 red
//! sender.submit(frame);
//! ```

pub mod artnet;
pub mod color;
mod discover;
pub mod e131;
pub mod look;
pub mod overlap;
pub mod scan;

mod dmx;
mod patch;
pub mod play;
pub mod punch;
pub mod rec;
mod rx;
mod socket;
mod transport;
mod tx;

pub use color::{
    ChannelRole, FixtureProfile, ProfileId, SegmentColor, WhiteMode, builtin_profiles,
    color_pipeline,
};
pub use discover::{discover, discover_at};
pub use dmx::{DMX_UNIVERSE_SIZE, DmxFrame, Universe};
pub use look::{FixtureLook, render_look};
pub use overlap::{Overlap, PatchSpan, find_overlaps, segment_spans};
pub use patch::pack_fixtures;
pub use play::{MaskedFrame, MaskedUniverse, ShowPlayer, composite};
pub use punch::PunchRecorder;
pub use rec::{RecEvent, RecWriter, read_rec, rec_duration_ms};
pub use rx::{DmxReceiver, RxConfig, RxPacket, RxProtocol};
pub use scan::{Axis, Corner, ScanOrder, demux_tile};
pub use socket::{rx_socket, tx_socket};
pub use transport::{ArtNetTransport, Dest, DmxTransport, SacnTransport};
pub use tx::DmxSender;
