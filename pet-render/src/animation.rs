//! Random-access sprite animation packs for the bundled GPT pet.

use image_webp::WebPDecoder;
use std::io::Cursor;
use tiny_skia::{IntSize, Pixmap};

const MAGIC: &[u8; 8] = b"GPTPK002";
const HEADER_LEN: usize = 16;
const TABLE_ENTRY_LEN: usize = 8;

// `build.rs` downloads these from the Forgejo generic package registry (or
// copies them from a local import/cache) into OUT_DIR.  The packs are not
// committed to git; see pet-render/assets/gpt/NOTICE.md.
const IDLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/idle.petpack"));
const SLEEP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/sleep.petpack"));
const FEED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/feed.petpack"));
const PLAY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/play.petpack"));
const CUDDLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/cuddle.petpack"));
const DANCE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/dance.petpack"));
const CLEAN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/clean.petpack"));
const WAKE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/wake.petpack"));
const GRUMPY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/grumpy.petpack"));
const ALERT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/gpt/alert.petpack"));

/// The bundled animation clips.  They are selected from the upstream GPT pack
/// in `hunmer/aboutme-pets` and converted by `scripts/import_gpt_animations.py`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Clip {
    Idle,
    Sleep,
    Feed,
    Play,
    Cuddle,
    Dance,
    Clean,
    Wake,
    Grumpy,
    Alert,
}

impl Clip {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Idle => IDLE,
            Self::Sleep => SLEEP,
            Self::Feed => FEED,
            Self::Play => PLAY,
            Self::Cuddle => CUDDLE,
            Self::Dance => DANCE,
            Self::Clean => CLEAN,
            Self::Wake => WAKE,
            Self::Grumpy => GRUMPY,
            Self::Alert => ALERT,
        }
    }
}

/// Metadata and random access into one `*.petpack` asset.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Animation {
    clip: Clip,
    bytes: &'static [u8],
    fps: u16,
    frames: u16,
    width: u16,
    height: u16,
}

impl Animation {
    pub(crate) fn load(clip: Clip) -> Option<Self> {
        let bytes = clip.bytes();
        if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
            return None;
        }
        let fps = u16::from_le_bytes(bytes[8..10].try_into().ok()?);
        let frames = u16::from_le_bytes(bytes[10..12].try_into().ok()?);
        let width = u16::from_le_bytes(bytes[12..14].try_into().ok()?);
        let height = u16::from_le_bytes(bytes[14..16].try_into().ok()?);
        if fps == 0 || frames == 0 || width == 0 || height == 0 {
            return None;
        }
        let table_len = usize::from(frames).checked_mul(TABLE_ENTRY_LEN)?;
        let payload_start = HEADER_LEN.checked_add(table_len)?;
        if payload_start > bytes.len() {
            return None;
        }
        Some(Self {
            clip,
            bytes,
            fps,
            frames,
            width,
            height,
        })
    }

    pub(crate) fn clip(self) -> Clip {
        self.clip
    }

    pub(crate) fn frame_count(self) -> usize {
        usize::from(self.frames)
    }

    pub(crate) fn duration_ms(self) -> u64 {
        u64::from(self.frames) * 1_000 / u64::from(self.fps)
    }

    /// Frame for an elapsed time.  Looping clips wrap; one-shot clips hold the
    /// last frame (callers normally switch away before that happens).
    pub(crate) fn frame_index(self, elapsed_ms: u64, looping: bool) -> usize {
        let frame = elapsed_ms
            .saturating_mul(u64::from(self.fps))
            .checked_div(1_000)
            .unwrap_or(0);
        let frames = u64::from(self.frames);
        if looping {
            (frame % frames) as usize
        } else {
            frame.min(frames.saturating_sub(1)) as usize
        }
    }

    pub(crate) fn decode(self, index: usize) -> Option<Pixmap> {
        let frame = self.frame_bytes(index)?;
        let mut decoder = WebPDecoder::new(Cursor::new(frame)).ok()?;
        let (width, height) = decoder.dimensions();
        if width != u32::from(self.width) || height != u32::from(self.height) {
            return None;
        }
        let pixels = usize::try_from(width).ok()? * usize::try_from(height).ok()?;
        let has_alpha = decoder.has_alpha();
        let expected = pixels.checked_mul(if has_alpha { 4 } else { 3 })?;
        let buffer_len = decoder.output_buffer_size().unwrap_or(expected);
        if buffer_len != expected {
            return None;
        }
        let mut buffer = vec![0; buffer_len];
        decoder.read_image(&mut buffer).ok()?;

        let mut rgba = if has_alpha {
            buffer
        } else {
            let mut expanded = Vec::with_capacity(pixels * 4);
            for rgb in buffer.chunks_exact(3) {
                expanded.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            expanded
        };
        premultiply(&mut rgba);
        let size = IntSize::from_wh(width, height)?;
        Pixmap::from_vec(rgba, size)
    }

    fn frame_bytes(self, index: usize) -> Option<&'static [u8]> {
        if index >= self.frame_count() {
            return None;
        }
        let entry = HEADER_LEN + index * TABLE_ENTRY_LEN;
        let offset = u32::from_le_bytes(self.bytes.get(entry..entry + 4)?.try_into().ok()?);
        let length = u32::from_le_bytes(self.bytes.get(entry + 4..entry + 8)?.try_into().ok()?);
        let payload_start = HEADER_LEN + self.frame_count() * TABLE_ENTRY_LEN;
        let start = payload_start.checked_add(usize::try_from(offset).ok()?)?;
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        self.bytes.get(start..end)
    }
}

fn premultiply(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_clip_has_visible_first_and_last_frames() {
        for clip in [
            Clip::Idle,
            Clip::Sleep,
            Clip::Feed,
            Clip::Play,
            Clip::Cuddle,
            Clip::Dance,
            Clip::Clean,
            Clip::Wake,
            Clip::Grumpy,
            Clip::Alert,
        ] {
            let Some(animation) = Animation::load(clip) else {
                // The packs live in the package registry, not in git.  A build
                // without network access falls back to the vector renderer.
                continue;
            };
            assert_eq!(animation.clip(), clip);
            assert_eq!(animation.frame_count(), 120);
            assert_eq!(animation.duration_ms(), 10_000);
            let first = animation.decode(0).expect("first frame");
            let last = animation
                .decode(animation.frame_count() - 1)
                .expect("last frame");
            assert_eq!((first.width(), first.height()), (280, 252));
            assert_eq!((last.width(), last.height()), (280, 252));
            assert!(first.data().iter().skip(3).step_by(4).any(|a| *a > 0));
            assert!(last.data().iter().skip(3).step_by(4).any(|a| *a > 0));
        }
    }

    #[test]
    fn frame_index_loops_or_clamps() {
        let Some(animation) = Animation::load(Clip::Idle) else {
            // Offline builds use empty placeholders and fall back to the
            // procedural renderer.
            return;
        };
        assert_eq!(animation.frame_index(0, true), 0);
        assert_eq!(animation.frame_index(1_000, true), 12);
        assert_eq!(animation.frame_index(10_000, true), 0);
        assert_eq!(animation.frame_index(60_000, false), 119);
    }
}
