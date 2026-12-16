use super::{annex::Size, Frame};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::watch,
    task::JoinHandle,
    time::timeout,
};

pub(super) const PROBE: &[u8] = include_bytes!("../probe.h264");
#[derive(Clone)]
pub(super) struct Decoder {
    pub path: PathBuf,
    pub modern: bool,
}

pub(super) struct Stream {
    pub size: Size,
    child: Child,
    output: JoinHandle<()>,
    pub frames: watch::Receiver<Option<Arc<Frame>>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.output.abort();
        let _ = self.child.start_kill();
        // The per-call runtime can disappear immediately after this drop.
        // Reap here on the dedicated decoder thread, without depending on
        // a later call to collect this child. Bound the wait on a stuck OS.
        let deadline = std::time::Instant::now() + Duration::from_millis(50);
        while matches!(self.child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Stream {
    pub async fn feed(&mut self, data: &[u8]) -> io::Result<()> {
        self.child
            .stdin
            .as_mut()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .write_all(data)
            .await
    }
    pub(super) async fn probe(mut self) -> Option<()> {
        self.feed(PROBE).await.ok()?;
        drop(self.child.stdin.take());
        self.frames.changed().await.ok()?;
        let frame = self.frames.borrow().clone()?;
        let pixels = self.size.0 * self.size.1;
        for (index, expected) in [(0, 81), (pixels, 90), (pixels + pixels / 4, 240)] {
            if frame.yuv.get(index)?.abs_diff(expected) > 4 {
                return None;
            }
        }
        self.child.wait().await.ok()?.success().then_some(())
    }
}

impl Decoder {
    pub fn start(&self, size: Size) -> Option<Stream> {
        let mut child = Command::new(&self.path)
            .args([
                "-v",
                "error",
                "-nostdin",
                "-xerror",
                "-protocol_whitelist",
                "pipe",
                "-max_alloc",
                "8388608",
                "-max_pixels",
                "393216",
                "-threads",
                "1",
                "-err_detect",
                "explode",
                "-flags",
                "low_delay",
                "-f",
                "h264",
                "-probesize",
                "32",
                "-analyzeduration",
                "1",
                "-i",
                "pipe:0",
                "-an",
                "-threads",
                "1",
            ])
            .args(if self.modern {
                ["-fps_mode", "passthrough"]
            } else {
                ["-vsync", "0"]
            })
            .args(["-pix_fmt", "yuv420p", "-f", "yuv4mpegpipe", "pipe:1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let (tx, frames) = watch::channel(None);
        let output = tokio::spawn(async move {
            let _ = pictures(stdout, size, tx).await;
        });
        Some(Stream {
            size,
            child,
            output,
            frames,
        })
    }

    pub async fn check(path: &Path) -> Option<Self> {
        // Cache only successful probes, and only for this exact executable.
        #[derive(PartialEq)]
        struct Binary(PathBuf, u64, SystemTime);
        static LAST: Mutex<Option<(Binary, bool)>> = Mutex::new(None);
        let meta = path.metadata().ok()?;
        let key = Binary(path.to_path_buf(), meta.len(), meta.modified().ok()?);
        if let Some((_, modern)) = LAST.lock().ok()?.as_ref().filter(|(bin, _)| bin == &key) {
            return Some(Self {
                path: path.to_path_buf(),
                modern: *modern,
            });
        }
        for modern in [true, false] {
            let decoder = Self {
                path: path.to_path_buf(),
                modern,
            };
            let probe = decoder.start(Size(448, 768))?;
            if matches!(
                timeout(Duration::from_secs(1), probe.probe()).await,
                Ok(Some(()))
            ) {
                *LAST.lock().ok()? = Some((key, modern));
                return Some(decoder);
            }
        }
        None
    }
}

async fn pictures(
    stdout: ChildStdout,
    Size(w, h): Size,
    tx: watch::Sender<Option<Arc<Frame>>>,
) -> io::Result<()> {
    // Y4M makes the child confirm the dimensions and format. Never trust a
    // length from the child or let a missing newline grow an allocation.
    let mut reader = BufReader::new(stdout);
    let mut header = Vec::new();
    loop {
        let c = reader.read_u8().await?;
        if c == b'\n' {
            break;
        }
        if header.len() >= 256 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        header.push(c);
    }
    let header = std::str::from_utf8(&header).map_err(|_| io::ErrorKind::InvalidData)?;
    if !header.starts_with(&format!("YUV4MPEG2 W{w} H{h} "))
        || !header
            .split_whitespace()
            .any(|s| matches!(s, "C420" | "C420jpeg" | "C420mpeg2" | "C420paldv"))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut matte = super::matte::Matte::default();
    loop {
        let mut marker = [0u8; 6];
        reader.read_exact(&mut marker).await?;
        if marker != *b"FRAME\n" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut yuv = vec![0; w * h * 3 / 2];
        reader.read_exact(&mut yuv).await?;
        let mut frame = Frame {
            w,
            h,
            yuv,
            matte: None,
        };
        frame.matte = matte.update(&frame);
        if tx.send(Some(Arc::new(frame))).is_err() {
            return Ok(());
        }
    }
}
