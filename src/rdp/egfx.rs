//! EGFX without decoding: H.264 access units are forwarded to the browser, and frame
//! acknowledgements are held back until the browser reports the frame decoded, so KRDP's
//! in-flight window paces the stream to what the browser can show.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ironrdp_dvc::{DvcClientProcessor, DvcMessage, DvcProcessor};
use ironrdp_egfx::client::GraphicsPipelineHandler;
use ironrdp_egfx::decode::{DecodedFrame, DecoderError, DecoderResult, H264Decoder};
use ironrdp_egfx::pdu::{FrameAcknowledgePdu, GfxPdu, QueueDepth};
use ironrdp_pdu::PduResult;

/// Frames acknowledged to KRDP before the browser reports them decoded. KRDP sizes its in-flight
/// window from its RTT to us (localhost, so ~2 frames); waiting for the browser's round trip
/// instead capped the stream near 35 fps. Beyond this backlog acks stop and KRDP slows down.
pub const ACK_AHEAD: usize = 6;

/// Video frames sent to the browser but not yet reported decoded; the session stops reading
/// from KRDP at this depth (KRDP can send at most ~2 frames past the last ack).
pub const MAX_UNACKED: usize = ACK_AHEAD + 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameEvent {
    Video { frame_id: u32, data: Vec<u8> },
    AckNow(u32),
}

#[derive(Debug)]
pub enum GfxEvent {
    Size(u16, u16),
    Frame(FrameEvent),
}

#[derive(Default)]
pub struct FrameTracker {
    current: Vec<u8>,
    /// Frames sent to the browser and not yet reported decoded.
    waiting: VecDeque<Waiting>,
    stats: Accumulated,
}

struct Waiting {
    id: u32,
    sent: Instant,
    acked_to_krdp: bool,
}

#[derive(Default)]
struct Accumulated {
    frames: u32,
    bytes: u64,
    acked: u32,
    ack_ms_total: f64,
}

/// Video pacing over one reporting window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameStats {
    pub frames: u32,
    pub bytes: u64,
    pub acked: u32,
    /// Mean time from sending a frame to the browser until it reported the frame decoded.
    pub mean_ack_ms: f64,
}

impl FrameTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_au(&mut self, au: &[u8]) {
        self.current.extend_from_slice(au);
    }

    pub fn complete(&mut self, frame_id: u32) -> FrameEvent {
        if self.current.is_empty() {
            return FrameEvent::AckNow(frame_id);
        }
        self.waiting.push_back(Waiting {
            id: frame_id,
            sent: Instant::now(),
            acked_to_krdp: false,
        });
        self.stats.frames += 1;
        self.stats.bytes += self.current.len() as u64;
        FrameEvent::Video {
            frame_id,
            data: std::mem::take(&mut self.current),
        }
    }

    /// Frames to acknowledge to KRDP now because the browser decoded them: `frame_id` and every
    /// older waiting frame (KRDP processes acks in order, so a frame the browser never reported is
    /// released too), minus those already acked ahead.
    pub fn browser_decoded(&mut self, frame_id: u32) -> Vec<u32> {
        let Some(i) = self.waiting.iter().position(|w| w.id == frame_id) else {
            return Vec::new();
        };
        let mut due = Vec::new();
        for w in self.waiting.drain(..=i) {
            self.stats.acked += 1;
            self.stats.ack_ms_total += w.sent.elapsed().as_secs_f64() * 1000.0;
            if !w.acked_to_krdp {
                due.push(w.id);
            }
        }
        due
    }

    /// Waiting frames within the first `ACK_AHEAD` that may be acknowledged to KRDP already.
    pub fn acks_due(&mut self) -> Vec<u32> {
        self.waiting
            .iter_mut()
            .take(ACK_AHEAD)
            .filter(|w| !w.acked_to_krdp)
            .map(|w| {
                w.acked_to_krdp = true;
                w.id
            })
            .collect()
    }

    pub fn unacked(&self) -> usize {
        self.waiting.len()
    }

    pub fn take_stats(&mut self) -> FrameStats {
        let s = std::mem::take(&mut self.stats);
        let mean_ack_ms = if s.acked == 0 {
            0.0
        } else {
            s.ack_ms_total / f64::from(s.acked)
        };
        FrameStats {
            frames: s.frames,
            bytes: s.bytes,
            acked: s.acked,
            mean_ack_ms,
        }
    }
}

pub type Shared = Arc<Mutex<FrameTracker>>;

pub struct ForwardDecoder(pub Shared);

impl H264Decoder for ForwardDecoder {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        self.0.lock().expect("frame tracker lock").push_au(data);
        // An error makes the pipeline drop the update instead of painting it; the session goes on.
        Err(DecoderError::msg("forwarded to browser"))
    }
}

pub struct GfxHandler {
    pub tracker: Shared,
    pub events: std::sync::mpsc::Sender<GfxEvent>,
}

impl GraphicsPipelineHandler for GfxHandler {
    fn on_reset_graphics(&mut self, width: u32, height: u32) {
        let clamp = |v: u32| u16::try_from(v).unwrap_or(u16::MAX);
        let _ = self
            .events
            .send(GfxEvent::Size(clamp(width), clamp(height)));
    }

    fn on_frame_complete(&mut self, frame_id: u32) {
        let event = self
            .tracker
            .lock()
            .expect("frame tracker lock")
            .complete(frame_id);
        let _ = self.events.send(GfxEvent::Frame(event));
    }
}

pub struct AckGate<P: DvcProcessor> {
    inner: P,
    acked: u32,
}

impl<P: DvcProcessor> AckGate<P> {
    pub fn new(inner: P) -> Self {
        Self { inner, acked: 0 }
    }

    pub fn ack(&mut self, frame_id: u32) -> Vec<DvcMessage> {
        self.acked = self.acked.wrapping_add(1);
        let ack = GfxPdu::FrameAcknowledge(FrameAcknowledgePdu {
            queue_depth: QueueDepth::Unavailable,
            frame_id,
            total_frames_decoded: self.acked,
        });
        vec![Box::new(ack) as DvcMessage]
    }
}

/// RDPGFX header cmdId of FRAME_ACKNOWLEDGE; every GfxPdu shares one `name()`, so the
/// encoded header is the only way to tell an acknowledgement apart.
const CMDID_FRAME_ACKNOWLEDGE: [u8; 2] = 0x000d_u16.to_le_bytes();

fn is_frame_ack(msg: &DvcMessage) -> bool {
    ironrdp_core::encode_vec(msg.as_ref())
        .is_ok_and(|b| b.get(..2) == Some(&CMDID_FRAME_ACKNOWLEDGE[..]))
}

impl<P: DvcProcessor> ironrdp_core::AsAny for AckGate<P> {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

impl<P: DvcProcessor> DvcProcessor for AckGate<P> {
    fn channel_name(&self) -> &str {
        self.inner.channel_name()
    }

    fn start(&mut self, channel_id: u32) -> PduResult<Vec<DvcMessage>> {
        self.inner.start(channel_id)
    }

    fn process(&mut self, channel_id: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        let mut out = self.inner.process(channel_id, payload)?;
        out.retain(|m| !is_frame_ack(m));
        Ok(out)
    }

    fn close(&mut self, channel_id: u32) {
        self.inner.close(channel_id)
    }
}

impl<P: DvcProcessor> DvcClientProcessor for AckGate<P> {}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_egfx::pdu::CapabilitiesAdvertisePdu;

    #[test]
    fn frame_with_video_waits_for_browser() {
        let mut t = FrameTracker::new();
        t.push_au(&[0, 0, 0, 1, 0x65]);
        assert_eq!(
            t.complete(3),
            FrameEvent::Video {
                frame_id: 3,
                data: vec![0, 0, 0, 1, 0x65]
            }
        );
        assert_eq!(t.unacked(), 1);
        assert_eq!(t.browser_decoded(3), vec![3]);
        assert_eq!(t.unacked(), 0);
        assert!(t.browser_decoded(3).is_empty());
    }

    #[test]
    fn browser_ack_also_acks_older_frames() {
        // KRDP acks in order; a frame the browser never reported (no output) must not wedge the window.
        let mut t = FrameTracker::new();
        for id in [1, 2, 3] {
            t.push_au(&[9]);
            t.complete(id);
        }
        assert_eq!(t.browser_decoded(2), vec![1, 2]);
        assert_eq!(t.unacked(), 1);
        assert_eq!(
            t.browser_decoded(7),
            Vec::<u32>::new(),
            "unknown id acks nothing"
        );
        assert_eq!(t.browser_decoded(3), vec![3]);
    }

    #[test]
    fn stats_count_frames_and_ack_latency() {
        let mut t = FrameTracker::new();
        for id in [1, 2] {
            t.push_au(&[9]);
            t.complete(id);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        t.browser_decoded(2);
        let s = t.take_stats();
        assert_eq!(s.frames, 2);
        assert_eq!(s.bytes, 2, "one byte per frame");
        assert_eq!(s.acked, 2);
        assert!(s.mean_ack_ms >= 20.0, "{}", s.mean_ack_ms);
        let s = t.take_stats();
        assert_eq!((s.frames, s.acked), (0, 0), "stats reset after take");
    }

    #[test]
    fn frame_without_video_acks_now() {
        let mut t = FrameTracker::new();
        assert_eq!(t.complete(4), FrameEvent::AckNow(4));
        assert_eq!(t.unacked(), 0);
    }

    #[test]
    fn multiple_aus_concatenate() {
        let mut t = FrameTracker::new();
        t.push_au(&[1, 2]);
        t.push_au(&[3]);
        assert_eq!(
            t.complete(1),
            FrameEvent::Video {
                frame_id: 1,
                data: vec![1, 2, 3]
            }
        );
        // the next frame starts empty
        assert_eq!(t.complete(2), FrameEvent::AckNow(2));
    }

    #[test]
    fn acks_ahead_up_to_window() {
        // KRDP keeps only ~2 frames in flight against a localhost RTT, so waiting for the browser's
        // round trip (~55 ms) capped the stream near 35 fps. Ack ahead, but only ACK_AHEAD frames.
        assert_eq!(ACK_AHEAD, 6);
        let mut t = FrameTracker::new();
        for id in 1..=8 {
            t.push_au(&[9]);
            t.complete(id);
        }
        assert_eq!(t.acks_due(), vec![1, 2, 3, 4, 5, 6]);
        assert!(t.acks_due().is_empty());
        assert!(t.browser_decoded(1).is_empty(), "already acked ahead");
        assert_eq!(
            t.acks_due(),
            vec![7],
            "window slides as the browser catches up"
        );
    }

    #[test]
    fn browser_decoded_returns_frames_not_acked_ahead() {
        let mut t = FrameTracker::new();
        for id in 1..=8 {
            t.push_au(&[9]);
            t.complete(id);
        }
        t.acks_due();
        assert_eq!(t.browser_decoded(8), vec![7, 8]);
        assert_eq!(t.unacked(), 0);
    }

    #[test]
    fn unacked_frames_are_bounded() {
        assert_eq!(MAX_UNACKED, ACK_AHEAD + 2);
        let mut t = FrameTracker::new();
        for id in 0..MAX_UNACKED as u32 {
            t.push_au(&[9]);
            t.complete(id);
        }
        assert_eq!(t.unacked(), MAX_UNACKED);
    }

    #[test]
    fn forward_decoder_collects_and_reports_error() {
        let shared: Shared = Arc::new(Mutex::new(FrameTracker::new()));
        let mut d = ForwardDecoder(shared.clone());
        assert!(
            d.decode(&[7, 7]).is_err(),
            "pipeline must not paint anything itself"
        );
        assert_eq!(
            shared.lock().unwrap().complete(5),
            FrameEvent::Video {
                frame_id: 5,
                data: vec![7, 7]
            }
        );
    }

    #[test]
    fn handler_emits_size_and_frames() {
        let shared: Shared = Arc::new(Mutex::new(FrameTracker::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut h = GfxHandler {
            tracker: shared.clone(),
            events: tx,
        };
        h.on_reset_graphics(1920, 1080);
        shared.lock().unwrap().push_au(&[1]);
        h.on_frame_complete(8);
        h.on_frame_complete(9);
        assert!(matches!(rx.try_recv(), Ok(GfxEvent::Size(1920, 1080))));
        assert!(matches!(
            rx.try_recv(),
            Ok(GfxEvent::Frame(FrameEvent::Video { frame_id: 8, .. }))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(GfxEvent::Frame(FrameEvent::AckNow(9)))
        ));
    }

    struct FakeInner;
    ironrdp_core::impl_as_any!(FakeInner);
    impl DvcProcessor for FakeInner {
        fn channel_name(&self) -> &str {
            "fake"
        }
        fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
            Ok(vec![])
        }
        fn process(&mut self, _: u32, _: &[u8]) -> PduResult<Vec<DvcMessage>> {
            let ack = GfxPdu::FrameAcknowledge(FrameAcknowledgePdu {
                queue_depth: QueueDepth::Unavailable,
                frame_id: 1,
                total_frames_decoded: 1,
            });
            let caps = GfxPdu::CapabilitiesAdvertise(CapabilitiesAdvertisePdu(vec![]));
            Ok(vec![
                Box::new(ack) as DvcMessage,
                Box::new(caps) as DvcMessage,
            ])
        }
    }

    fn decode(m: &DvcMessage) -> GfxPdu {
        let bytes = ironrdp_core::encode_vec(m.as_ref()).unwrap();
        ironrdp_core::decode::<GfxPdu>(&bytes).unwrap()
    }

    #[test]
    fn ack_gate_filters_frame_acknowledge() {
        let mut g = AckGate::new(FakeInner);
        let out = g.process(1, &[]).unwrap();
        assert_eq!(out.len(), 1);
        assert!(matches!(decode(&out[0]), GfxPdu::CapabilitiesAdvertise(_)));
    }

    #[test]
    fn ack_gate_ack_encodes_pdu() {
        let mut g = AckGate::new(FakeInner);
        let out = g.ack(9);
        assert_eq!(out.len(), 1);
        match decode(&out[0]) {
            GfxPdu::FrameAcknowledge(a) => {
                assert_eq!(a.frame_id, 9);
                assert_eq!(a.total_frames_decoded, 1);
            }
            other => panic!("{other:?}"),
        }
    }
}
