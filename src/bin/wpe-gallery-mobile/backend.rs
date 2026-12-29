//! Bounded decoding and command execution away from the render thread.
use crate::settings::Selection;
use anyhow::{Context, Result, ensure};
use futures::channel::oneshot;
use gpui::RenderImage;
use image::{DynamicImage, Frame, ImageDecoder, ImageReader};
use std::{
    io::{BufRead, BufReader, Cursor, Read, Seek, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
};
use wpe_gallery::media;

pub type Picture = Arc<RenderImage>;
type Reply = oneshot::Sender<Result<Picture>>;
type Answer = oneshot::Receiver<Result<Picture>>;

const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(PartialEq)]
enum Size {
    Tile,
    Original,
}

fn decode(input: impl BufRead + Seek, size: Size) -> Result<Picture> {
    let mut reader = ImageReader::new(input).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= 16_777_216,
        "Preview dimensions exceed the decoder limit."
    );
    let pixels = DynamicImage::from_decoder(decoder)?.into_rgba8();
    let mut image = if size == Size::Tile {
        crate::resample::tile(pixels)
    } else {
        pixels
    };
    // GPUI's Blade renderer samples BGRA. Keep the original pixels and let
    // the GPU clip and position them as a finger moves.
    for pixel in image.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![Frame::new(
        image
    )])))
}

fn thumbnail(directory: PathBuf, preview: PathBuf) -> Result<Picture> {
    let name = preview
        .strip_prefix(&directory)?
        .to_str()
        .context("Invalid preview name.")?;
    let file = media::open_contained_file(&directory, name)?;
    ensure!(file.metadata()?.len() <= MAX_BYTES, "Oversized thumbnail.");
    decode(BufReader::new(file), Size::Tile)
}

const MAX_REQUEST: usize = 128 * 1024;

fn request(selection: &impl serde::Serialize) -> Result<Vec<u8>> {
    let input = serde_json::to_vec(selection)?;
    ensure!(input.len() <= MAX_REQUEST, "Too many property overrides.");
    Ok(input)
}

#[derive(Debug, Eq, PartialEq)]
pub enum Applied {
    Complete,
    Plasma,
    Lock,
    Both,
}

impl Applied {
    fn from_code(code: Option<i32>) -> Result<Self> {
        match code {
            Some(0) => Ok(Self::Complete),
            Some(3) => Ok(Self::Plasma),
            Some(4) => Ok(Self::Lock),
            Some(5) => Ok(Self::Both),
            _ => anyhow::bail!("The service could not set this wallpaper."),
        }
    }

    pub fn message(&self, target: &str) -> &'static str {
        match self {
            Self::Complete => match target {
                "home" => "Home screen updated.",
                "lock" => "Lock screen updated.",
                _ => "Home and lock screens updated.",
            },
            Self::Plasma => "Saved. Choose Wallpaper Engine in Plasma wallpaper settings.",
            Self::Lock => "Saved. Choose lock.png in Lock Screen settings.",
            Self::Both => {
                "Saved. Choose Wallpaper Engine in Plasma and lock.png in Lock Screen settings."
            }
        }
    }
}

pub fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound)
}

#[derive(serde::Serialize)]
struct SetRequest<'a> {
    #[serde(flatten)]
    selection: &'a Selection,
    width: u32,
    height: u32,
}

pub fn apply(target: &str, selection: &Selection, [width, height]: [u32; 2]) -> Result<Applied> {
    let input = request(&SetRequest {
        selection,
        width,
        height,
    })?;
    let mut child = Command::new("nx-wall")
        .args(["set", target])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().expect("piped stdin").write_all(&input);
    let status = child.wait()?;
    written?;
    Applied::from_code(status.code())
}

type Process = Arc<Mutex<Option<Child>>>;

struct RenderJob {
    selection: Selection,
    process: Process,
    reply: Reply,
}

pub struct Preview {
    process: Process,
    answer: Answer,
}

impl Preview {
    fn new(selection: Selection) -> (Self, RenderJob) {
        let (reply, answer) = oneshot::channel();
        let process = Arc::new(Mutex::new(None));
        let job = RenderJob {
            selection,
            reply,
            process: process.clone(),
        };
        (Self { process, answer }, job)
    }

    pub async fn receive(mut self) -> Result<Picture> {
        (&mut self.answer).await?
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        // Cancellation races with spawn. Closing first guarantees the worker
        // either sees a cancelled reply or publishes a child that we can kill.
        self.answer.close();
        if let Some(child) = self.process.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}

impl RenderJob {
    fn render(&self, command: &mut Command) -> Result<Picture> {
        let input = request(&self.selection)?;
        let (stdin, stdout) = self.start(command)?;
        self.receive(stdin, stdout, &input)
    }

    fn start(&self, command: &mut Command) -> Result<(ChildStdin, ChildStdout)> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        {
            let mut slot = self.process.lock().unwrap();
            if self.reply.is_canceled() {
                drop(slot);
                let _ = child.kill();
                child.wait()?;
                anyhow::bail!("Preview cancelled.");
            }
            *slot = Some(child);
        }
        Ok((stdin, stdout))
    }

    fn receive(&self, mut stdin: ChildStdin, stdout: ChildStdout, input: &[u8]) -> Result<Picture> {
        let mut bytes = Vec::new();
        let output = stdin.write_all(input).and_then(|()| {
            drop(stdin);
            stdout.take(MAX_BYTES + 1).read_to_end(&mut bytes)
        });
        // Only this thread waits on nx-wall, including cancellation and
        // malformed output. No pipe read or wait holds the process mutex.
        let mut child = self.process.lock().unwrap().take().expect("active preview");
        if output.is_err() || bytes.len() as u64 > MAX_BYTES {
            let _ = child.kill();
        }
        let result = child.wait()?;
        output?;
        ensure!(
            result.success() && !self.reply.is_canceled(),
            "Could not render."
        );
        ensure!(bytes.len() as u64 <= MAX_BYTES, "Oversized preview.");
        decode(Cursor::new(bytes), Size::Original)
    }
}

struct Tile {
    directory: PathBuf,
    preview: PathBuf,
    reply: Reply,
}

pub struct Workers {
    tiles: mpsc::SyncSender<Tile>,
    render: mpsc::Sender<RenderJob>,
}

impl Workers {
    pub fn new() -> Self {
        let (tiles, queue) = mpsc::sync_channel::<Tile>(32);
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..2 {
            let queue = queue.clone();
            std::thread::spawn(move || {
                loop {
                    let job = queue.lock().unwrap().recv();
                    let Ok(job) = job else { break };
                    if !job.reply.is_canceled() {
                        let _ = job.reply.send(thumbnail(job.directory, job.preview));
                    }
                }
            });
        }
        let (render, queue) = mpsc::channel::<RenderJob>();
        std::thread::spawn(move || {
            while let Ok(job) = queue.recv() {
                if !job.reply.is_canceled() {
                    let result =
                        job.render(Command::new("nx-wall").args(["preview", "--uncropped"]));
                    let _ = job.reply.send(result);
                }
            }
        });
        Self { tiles, render }
    }

    pub fn tile(&self, directory: PathBuf, preview: PathBuf) -> Option<Answer> {
        let (reply, result) = oneshot::channel();
        self.tiles
            .try_send(Tile {
                directory,
                preview,
                reply,
            })
            .ok()?;
        Some(result)
    }

    pub fn preview(&self, selection: Selection) -> Preview {
        let (preview, job) = Preview::new(selection);
        let _ = self.render.send(job);
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_preserves_native_pixels_and_uses_bgra() {
        let mut bytes = Cursor::new(Vec::new());
        let rgb = image::RgbImage::from_pixel(17, 9, image::Rgb([10, 44, 75]));
        rgb.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.set_position(0);
        let picture = decode(bytes.clone(), Size::Original).unwrap();
        assert_eq!(decode(bytes, Size::Tile).unwrap().size(0).width.0, 17);
        assert_eq!(picture.size(0).width.0, 17);
        assert_eq!(&picture.as_bytes(0).unwrap()[..4], &[75, 44, 10, 255]);
        assert!(decode(Cursor::new(b"invalid"), Size::Original).is_err());
    }
    #[test]
    fn saved_settings_report_remaining_desktop_actions() {
        for (code, outcome) in [
            (0, Applied::Complete),
            (3, Applied::Plasma),
            (4, Applied::Lock),
            (5, Applied::Both),
        ] {
            let applied = Applied::from_code(Some(code)).unwrap();
            assert_eq!(applied, outcome);
            let message = applied.message("both");
            assert_eq!(message.contains("Plasma"), matches!(code, 3 | 5));
            assert_eq!(message.contains("lock.png"), matches!(code, 4 | 5));
        }
        for code in [None, Some(1), Some(2), Some(6)] {
            assert!(Applied::from_code(code).is_err());
        }
    }

    #[test]
    fn dropping_a_still_interrupts_the_pipe_and_reaps_before_next_request() {
        use std::{fs, time::Duration};
        let (first, job) = Preview::new(Selection::new("first"));
        let (second, next) = Preview::new(Selection::new("second"));
        let (stdin, stdout) = job.start(Command::new("sleep").arg("30")).unwrap();
        let pid = first.process.lock().unwrap().as_ref().unwrap().id();
        let (complete, done) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            assert!(job.receive(stdin, stdout, b"{}").is_err());
            assert!(next.render(&mut Command::new("false")).is_err());
            complete.send(()).unwrap();
        });
        drop(first);
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!fs::exists(format!("/proc/{pid}")).unwrap());
        assert!(second.process.lock().unwrap().is_none());
        worker.join().unwrap();
    }
}
