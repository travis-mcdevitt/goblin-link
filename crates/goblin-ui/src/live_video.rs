//! Receive only. The display never owns the microphone or the call.
mod annex;
mod decoder;
mod matte;
use decoder::{Decoder, Stream};
use goblin_ipc::types::VideoState;
use std::{io, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{oneshot, watch},
    time::{sleep, sleep_until, timeout, Instant},
};

const GAP: Duration = VideoState::STALE_AFTER;
const MAX_UNIT: usize = 256 * 1024;

/// Only complete, dimension-checked 4:2:0 pictures leave the worker.
pub struct Frame {
    w: usize,
    h: usize,
    yuv: Vec<u8>,
    pub(crate) matte: Option<[u8; 3]>,
}

impl Frame {
    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    pub fn planes(&self) -> (&[u8], &[u8], &[u8]) {
        let pixels = self.w * self.h;
        let (y, chroma) = self.yuv.split_at(pixels);
        let (u, v) = chroma.split_at(pixels / 4);
        (y, u, v)
    }
    /// BT.601 limited range for SDL backends without planar texture support.
    pub fn rgb(&self) -> Vec<u8> {
        let (y, u, v) = self.planes();
        let mut rgb = Vec::with_capacity(y.len() * 3);
        for (i, &luma) in y.iter().enumerate() {
            let j = (i / self.w / 2) * (self.w / 2) + (i % self.w) / 2;
            rgb.extend_from_slice(&rgb_pixel(luma, u[j], v[j]));
        }
        rgb
    }
}

fn rgb_pixel(y: u8, u: u8, v: u8) -> [u8; 3] {
    let a = 298 * (i32::from(y) - 16);
    let b = i32::from(u) - 128;
    let c = i32::from(v) - 128;
    [a + 409 * c, a - 100 * b - 208 * c, a + 516 * b]
        .map(|value| ((value + 128) >> 8).clamp(0, 255) as u8)
}

#[derive(Clone, Default)]
enum View {
    #[default]
    Starting,
    Live(Arc<Frame>),
    Unavailable,
}

pub(crate) struct Receiver {
    _stop: oneshot::Sender<()>,
    view: watch::Receiver<View>,
    shown: View,
    source_lost: bool,
}
impl Receiver {
    pub fn start(socket: PathBuf) -> Option<Self> {
        let (stop, mut stopped) = oneshot::channel();
        let (tx, view) = watch::channel(View::Starting);
        std::thread::Builder::new()
            .name("call-video".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async {
                        tokio::select! {
                            _=&mut stopped=>{},
                            _=run(socket,&tx)=>{}
                        }
                    });
                }
                tx.send_replace(View::Unavailable);
            })
            .ok()?;
        Some(Self {
            _stop: stop,
            view,
            shown: View::Starting,
            source_lost: false,
        })
    }
    pub fn changed(&mut self) -> bool {
        let view = self.view.borrow_and_update();
        if !view.has_changed() {
            return false;
        }
        self.shown = view.clone();
        true
    }
    // A picture buffered in the relay may arrive after the daemon has
    // already noticed the gap. Only a new Live report lifts that veto.
    pub fn observe(&mut self, state: Option<VideoState>) {
        match state {
            Some(VideoState::Unavailable) => self.source_lost = true,
            Some(VideoState::Live) => self.source_lost = false,
            _ => {}
        }
    }
    pub fn unavailable(&self) -> bool {
        self.source_lost || matches!(self.shown, View::Unavailable)
    }
    pub fn frame(&self) -> Option<Arc<Frame>> {
        match &self.shown {
            View::Live(f) if !self.source_lost => Some(f.clone()),
            _ => None,
        }
    }
}

async fn run(socket: PathBuf, tx: &watch::Sender<View>) -> Option<()> {
    let path = std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("ffmpeg"))
        .find(|p| p.is_file())?;
    let decoder = Decoder::check(&path).await?;
    let stream = timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(sock) = UnixStream::connect(&socket).await {
                break sock;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .ok()?;
    display(stream, decoder, tx).await.ok()
}

async fn read_unit(reader: &mut tokio::net::unix::ReadHalf<'_>) -> io::Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if !(1..=MAX_UNIT).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn display(
    mut socket: UnixStream,
    decoder: Decoder,
    tx: &watch::Sender<View>,
) -> io::Result<()> {
    let (mut input, mut feedback) = socket.split();
    feedback.write_u8(b'R').await?;
    let mut stream: Option<Stream> = None;
    let mut failures = 0;
    let mut decoder_deadline = Instant::now() + GAP;
    let mut last_input = Instant::now();
    let mut acknowledged = false;
    loop {
        // Keep a partial read alive while consuming output and handling stalls.
        let unit = read_unit(&mut input);
        tokio::pin!(unit);
        loop {
            // Buffered output must not keep an old picture on screen after
            // input stops. New input must not keep a stalled decoder alive.
            let deadline = if stream.is_some() {
                decoder_deadline.min(last_input + GAP)
            } else {
                decoder_deadline
            };
            let mut fault = false;
            let mut consumed = false;
            tokio::select! {
                packet=&mut unit=>{
                    let data=packet?;
                    consumed=true;
                    if let Some(info)=annex::inspect(&data){
                        let changed=info.size.is_some_and(|sz|stream.as_ref().is_some_and(|s|sz!=s.size));
                        if changed {
                            tx.send_replace(View::Unavailable);
                            stream=None;
                        }
                        if stream.is_none() && info.idr {
                            if let Some(size)=info.size {
                                stream=decoder.start(size);
                                decoder_deadline=Instant::now()+GAP;
                                fault=stream.is_none();
                            }
                        }
                        if let Some(s)=stream.as_mut(){
                            // Overflow resets the relay even if the decoder stays open.
                            // Confirm the first picture after each new keyframe.
                            if info.idr {
                                acknowledged = false;
                            }
                            last_input=Instant::now();
                            if matches!(tokio::time::timeout_at(decoder_deadline,s.feed(&data)).await,Ok(Ok(()))){break}
                            fault=true;
                        }else if !changed && !fault && !info.idr {break}
                    }
                }
                picture=async {
                    let Some(s)=stream.as_mut() else {return std::future::pending().await};
                    s.frames.changed().await.ok()?;
                    let picture=s.frames.borrow_and_update().clone();
                    picture
                }=>{
                    if let Some(picture)=picture{
                        decoder_deadline=Instant::now()+GAP;
                        tx.send_replace(View::Live(picture));
                        if !acknowledged {
                            feedback.write_u8(b'L').await?;
                            acknowledged = true;
                        }
                        continue;
                    }
                    fault=true;
                }
                _=sleep_until(deadline)=>{
                    // A gap is recoverable. Count a decoder that has input but
                    // produces nothing against the single restart allowance.
                    fault=stream.is_some() && last_input.elapsed()<GAP-Duration::from_millis(100);
                }
            }
            stream = None;
            tx.send_replace(View::Unavailable);
            if fault {
                failures += 1;
                if failures >= 2 {
                    return Ok(());
                }
            }
            decoder_deadline = Instant::now() + GAP;
            feedback.write_u8(b'K').await?;
            if consumed {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests;
