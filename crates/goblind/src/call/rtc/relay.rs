//! One local reader. A slow or departed display can never block the media task.
use muse_rtc::video::{Unit, MAX_UNIT};
use std::{
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
    sync::{mpsc, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::timeout,
};

struct SocketFile(PathBuf, u64);
impl Drop for SocketFile {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.0).is_ok_and(|m| m.ino() == self.1) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}
struct Queued {
    unit: Unit,
    epoch: u64,
    _budget: OwnedSemaphorePermit,
}
#[derive(Default)]
struct Feedback {
    epoch: AtomicU64,
    live: AtomicBool,
}
impl Feedback {
    fn reset(&self) {
        self.live.store(false, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
}

pub(super) struct Relay {
    send: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    feedback: Arc<Feedback>,
    epoch: Option<u64>,
    worker: JoinHandle<()>,
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
impl Relay {
    pub async fn open(path: &Path) -> io::Result<Self> {
        // The daemon owns the private runtime directory. Never replace another file.
        let listener = UnixListener::bind(path)?;
        let file = SocketFile(path.to_owned(), std::fs::symlink_metadata(path)?.ino());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        let (mut reader, mut writer) = timeout(Duration::from_secs(3), async {
            let (mut stream, _) = listener.accept().await?;
            if stream.peer_cred()?.uid() != std::fs::metadata(path)?.uid()
                || stream.read_u8().await? != b'R'
            {
                return Err(io::Error::other("display unavailable"));
            }
            Ok(stream.into_split())
        })
        .await??;
        drop(file);
        let (send, mut rx) = mpsc::channel::<Queued>(8);
        let feedback = Arc::new(Feedback::default());
        let f = feedback.clone();
        let worker = tokio::spawn(async move {
            let output = async {
                while let Some(q) = rx.recv().await {
                    if q.epoch != f.epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    let n = q.unit.bytes.len() as u32;
                    writer.write_u32(n).await?;
                    writer.write_all(&q.unit.bytes).await?;
                }
                Ok::<_, io::Error>(())
            };
            let input = async {
                loop {
                    match reader.read_u8().await {
                        Ok(b'K') => f.reset(),
                        Ok(b'L') => f.live.store(true, Ordering::Release),
                        _ => break,
                    }
                }
            };
            tokio::select! {_ = output=>{},_=input=>{}}
            f.reset();
        });
        Ok(Self {
            send,
            bytes: Arc::new(Semaphore::new(512 * 1024)),
            feedback,
            epoch: None,
            worker,
        })
    }
    pub fn live(&self) -> bool {
        !self.send.is_closed()
            && self.epoch == Some(self.feedback.epoch.load(Ordering::Acquire))
            && self.feedback.live.load(Ordering::Acquire)
    }
    pub fn needs_key(&self) -> bool {
        !self.send.is_closed() && self.epoch != Some(self.feedback.epoch.load(Ordering::Acquire))
    }
    pub fn push(&mut self, unit: Unit) {
        let epoch = self.feedback.epoch.load(Ordering::Acquire);
        if self.send.is_closed() || (!unit.idr && self.epoch != Some(epoch)) {
            return;
        }
        if unit.bytes.is_empty() || unit.bytes.len() > MAX_UNIT {
            self.feedback.reset();
            return;
        }
        let Ok(permit) = self
            .bytes
            .clone()
            .try_acquire_many_owned(unit.bytes.len() as u32)
        else {
            self.feedback.reset();
            return;
        };
        // Ignore any late acknowledgment from before the reset. Clear it
        // before publishing the keyframe so a fast new reply is retained.
        if self.epoch != Some(epoch) {
            self.feedback.live.store(false, Ordering::Release);
        }
        if self
            .send
            .try_send(Queued {
                unit,
                epoch,
                _budget: permit,
            })
            .is_err()
        {
            self.feedback.reset();
        } else {
            self.epoch = Some(epoch);
        }
    }
}
