//! Screen streaming. One thread per viewer, alive only while that viewer is watching.

use crate::net::{binary, FRAME};
use anyhow::{Context, Result};
use image::{codecs::jpeg::JpegEncoder, DynamicImage};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone, Copy)]
pub struct Quality {
    pub fps: u32,
    pub quality: u8,
    /// Frames wider than this are scaled down; 0 keeps the native size.
    pub max_width: u32,
}

/// Dropping the handle stops the thread.
pub struct Capture(Arc<AtomicBool>);

impl Drop for Capture {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn frame(monitor: &xcap::Monitor, q: Quality) -> Result<Vec<u8>> {
    let mut img = DynamicImage::ImageRgba8(monitor.capture_image()?);
    if q.max_width != 0 && img.width() > q.max_width {
        let height = (u64::from(img.height()) * u64::from(q.max_width) / u64::from(img.width())).max(1) as u32;
        img = img.thumbnail_exact(q.max_width, height);
    }
    let mut out = Vec::new();
    // JPEG has no alpha channel.
    JpegEncoder::new_with_quality(&mut out, q.quality).encode_image(&img.to_rgb8())?;
    Ok(out)
}

fn primary() -> Result<xcap::Monitor> {
    let mut all = xcap::Monitor::all()?.into_iter();
    let first = all.next().context("no display found")?;
    if first.is_primary().unwrap_or(false) {
        return Ok(first);
    }
    Ok(all.find(|m| m.is_primary().unwrap_or(false)).unwrap_or(first))
}

/// The OS capture call can block without ever failing, which would leave the viewer waiting.
fn watch_for_stall(session: u32, stop: Arc<AtomicBool>, first: Arc<AtomicBool>, out: mpsc::Sender<Message>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(8));
        if !stop.load(Ordering::SeqCst) && !first.load(Ordering::SeqCst) {
            let message = "the system has not returned a screen image. Check for a permission prompt on that laptop, \
                           or restart pulse-agent.";
            crate::log!("screen capture is stalled: {message}");
            let msg = serde_json::json!({"type": "error", "session": session, "message": message});
            let _ = out.blocking_send(Message::text(msg.to_string()));
        }
    });
}

pub fn start(session: u32, q: Quality, out: mpsc::Sender<Message>) -> Capture {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let first = Arc::new(AtomicBool::new(false));
    watch_for_stall(session, stop.clone(), first.clone(), out.clone());
    std::thread::spawn(move || {
        let interval = Duration::from_secs(1) / q.fps;
        let result = (|| -> Result<()> {
            let monitor = primary()?;
            while !flag.load(Ordering::SeqCst) {
                let started = Instant::now();
                let jpeg = frame(&monitor, q)?;
                // The capture above takes a while; never send a frame after being told to stop.
                if flag.load(Ordering::SeqCst) || out.blocking_send(binary(session, FRAME, &jpeg)).is_err() {
                    break;
                }
                first.store(true, Ordering::SeqCst);
                std::thread::sleep(interval.saturating_sub(started.elapsed()));
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::log!("screen capture failed: {e}");
            let msg = serde_json::json!({"type": "error", "session": session, "message": format!("screen capture failed: {e}")});
            let _ = out.blocking_send(Message::text(msg.to_string()));
        }
    });
    Capture(stop)
}
