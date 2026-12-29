//! Interactive motion is opt-in. The preview worker renders only on demand,
//! while crop and property edits use the full-resolution still frame.
use super::*;
use futures::channel::oneshot;
use image::{Frame, RgbaImage};
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

type FrameRequest = oneshot::Sender<Picture>;

struct Stream {
    requests: mpsc::SyncSender<FrameRequest>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Stream {
    fn start(selection: Selection, [width, height]: [u32; 2]) -> Self {
        let (requests, rx) = mpsc::sync_channel::<FrameRequest>(1);
        let child = Arc::new(Mutex::new(None));
        let owner = Arc::clone(&child);
        // Only this thread waits on the renderer, including after a stop.
        std::thread::spawn(move || {
            let Ok(mut request) = serde_json::to_vec(&selection) else {
                return;
            };
            request.push(b'\n');
            let Ok(mut process) = Command::new("nx-wall")
                .args(["motion", "--size", &format!("{width}x{height}")])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            let mut input = process.stdin.take().expect("piped stdin");
            let mut output = process.stdout.take().expect("piped stdout");
            *owner.lock().unwrap() = Some(process);
            if input.write_all(&request).is_ok() {
                while let Ok(reply) = rx.recv() {
                    if reply.is_canceled() || input.write_all(b"R").is_err() {
                        break;
                    }
                    // nx-wall already sends opaque, top-down BGRA.
                    let mut pixels = RgbaImage::new(width, height);
                    if output.read_exact(&mut pixels).is_err() {
                        break;
                    }
                    let frame = RenderImage::new(smallvec::smallvec![Frame::new(pixels)]);
                    if reply.send(Arc::new(frame)).is_err() {
                        break;
                    }
                }
            }
            let process = owner.lock().unwrap().take();
            if let Some(mut child) = process {
                let _ = child.kill();
                let _ = child.wait();
            }
        });
        Self { requests, child }
    }

    async fn next_frame(&self) -> Option<Picture> {
        let (reply, frame) = oneshot::channel();
        self.requests.try_send(reply).ok()?;
        frame.await.ok()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Interrupt a blocked read immediately on pause or loss of focus.
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}

pub struct Playback {
    pub frame: Option<Picture>,
    _task: Task<()>,
}

impl Gallery {
    pub fn pause(&mut self, cx: &mut Context<Self>) {
        if let Some(playback) = self.editor.as_mut().and_then(|e| e.playback.take()) {
            if let Some(old) = playback.frame {
                cx.defer(move |cx| cx.drop_image(old, None));
            }
            cx.notify();
        }
    }

    pub fn toggle_motion(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.playback.is_some() {
            self.pause(cx);
            return;
        }
        if editor.sheet.is_some()
            || editor.preview.is_some()
            || editor.picture.is_none()
            || editor.error.is_some()
            || self.library.items[editor.index].kind == "image"
        {
            return;
        }
        self.status = None;
        let selection = editor.settings.clone();
        let dimensions = self.viewport.motion();
        let period = Duration::from_secs_f64(1. / f64::from(selection.fps.clamp(1, 8)));
        let task = cx.spawn(async move |this, cx| {
            let stream = Stream::start(selection, dimensions);
            loop {
                let start = Instant::now();
                let Some(frame) = stream.next_frame().await else {
                    let _ = this.update(cx, |this, cx| {
                        this.pause(cx);
                        this.status = Some("Motion stopped. Showing a still preview.".into());
                        cx.notify();
                    });
                    break;
                };
                let update = this.update(cx, |this, cx| {
                    let playback = this.editor.as_mut()?.playback.as_mut()?;
                    if let Some(old) = playback.frame.replace(frame) {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                    Some(())
                });
                if !matches!(update, Ok(Some(()))) {
                    break;
                }
                // One outstanding frame, even when a scene renders slowly.
                cx.background_executor()
                    .timer(period.saturating_sub(start.elapsed()))
                    .await;
            }
        });
        editor.playback = Some(Playback {
            frame: None,
            _task: task,
        });
        cx.notify();
    }
}
