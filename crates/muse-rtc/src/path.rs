//! ICE-lite checks on connected UDP sockets or RFC 4571 framed TCP.
use crate::{wire, Answer, Offer};
use std::net::SocketAddr;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    time::{interval, timeout, Duration, Instant},
};

enum Socket {
    Udp(UdpSocket),
    Tcp(TcpStream, Vec<u8>),
}
pub struct Path {
    socket: Socket,
    user: String,
    password: String,
    tie: u64,
    pending: Vec<([u8; 12], Instant)>,
    consent: Instant,
    checked: Instant,
}
impl Path {
    async fn candidate(
        addr: SocketAddr,
        udp: bool,
        user: String,
        password: String,
        tie: u64,
    ) -> Option<Self> {
        let socket = if udp {
            let s = UdpSocket::bind(if addr.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            })
            .await
            .ok()?;
            s.connect(addr).await.ok()?;
            Socket::Udp(s)
        } else {
            let s = TcpStream::connect(addr).await.ok()?;
            s.set_nodelay(true).ok()?;
            Socket::Tcp(s, vec![])
        };
        let now = Instant::now();
        let mut p = Self {
            socket,
            user,
            password,
            tie,
            pending: vec![],
            consent: now,
            checked: now,
        };
        let mut timer = interval(Duration::from_millis(200));
        loop {
            tokio::select! {
                _=timer.tick()=>p.probe(false).await?,
                b=p.recv()=>if p.verify(&b?){return Some(p)}
            }
        }
    }

    pub async fn connect(offer: &Offer, answer: Answer) -> Option<Self> {
        let ep = &offer.endpoint;
        let mut addresses: Vec<_> = answer
            .ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, ep.port))
            .collect();
        if let Ok(found) = tokio::net::lookup_host((ep.host.as_str(), ep.port)).await {
            for addr in found {
                if !(crate::allowed(addr.ip()) || cfg!(test) && addr.ip().is_loopback()) {
                    return None;
                }
                if !addresses.contains(&addr) && addresses.len() < 8 {
                    addresses.push(addr);
                }
            }
        }
        let tie = rand::random();
        let mut race = tokio::task::JoinSet::new();
        for addr in addresses {
            for udp in [true, false] {
                race.spawn(Self::candidate(
                    addr,
                    udp,
                    format!("{}:{}", answer.ufrag, offer.client),
                    offer.password.clone(),
                    tie,
                ));
            }
        }
        while let Some(result) = race.join_next().await {
            if let Ok(Some(mut p)) = result {
                race.abort_all();
                p.pending.clear();
                p.probe(true).await?;
                return Some(p);
            }
        }
        None
    }

    pub async fn send(&mut self, data: &[u8]) -> Option<()> {
        timeout(Duration::from_millis(100), async {
            match &mut self.socket {
                Socket::Udp(s) => (s.send(data).await.ok()? == data.len()).then_some(()),
                Socket::Tcp(s, _) => {
                    let mut frame = Vec::with_capacity(data.len() + 2);
                    frame.extend(u16::try_from(data.len()).ok()?.to_be_bytes());
                    frame.extend(data);
                    s.write_all(&frame).await.ok()
                }
            }
        })
        .await
        .ok()?
    }

    // The audio timer can cancel this future after any read. Keep a partial
    // length or payload on the socket until it is complete.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        let mut buf = [0u8; 8192];
        match &mut self.socket {
            Socket::Udp(s) => {
                let n = s.recv(&mut buf).await.ok()?;
                Some(buf[..n].to_vec())
            }
            Socket::Tcp(s, partial) => loop {
                if partial.len() >= 2 {
                    let len = u16::from_be_bytes([partial[0], partial[1]]) as usize;
                    if len > 8192 {
                        return None;
                    }
                    if partial.len() >= 2 + len {
                        let data = partial[2..2 + len].to_vec();
                        partial.drain(..2 + len);
                        return Some(data);
                    }
                }
                let n = s.read(&mut buf).await.ok()?;
                if n == 0 {
                    return None;
                }
                partial.extend_from_slice(&buf[..n]);
            },
        }
    }
    async fn probe(&mut self, nominate: bool) -> Option<()> {
        let id = rand::random();
        let b = wire::check(
            id,
            &self.user,
            &self.password,
            matches!(self.socket, Socket::Udp(_)),
            self.tie,
            nominate,
        )?;
        self.checked = Instant::now();
        self.pending
            .retain(|(_, t)| t.elapsed() <= Duration::from_secs(5));
        if self.pending.len() >= 64 {
            return None;
        }
        self.pending.push((id, self.checked));
        self.send(&b).await
    }
    pub fn verify(&mut self, data: &[u8]) -> bool {
        let Some(tx) = data.get(8..20) else {
            return false;
        };
        let Some(i) = self
            .pending
            .iter()
            .position(|(id, t)| tx == id && t.elapsed() <= Duration::from_secs(5))
        else {
            return false;
        };
        if !wire::authenticated(data, self.pending[i].0, &self.password) {
            return false;
        }
        self.pending.swap_remove(i);
        self.consent = Instant::now();
        true
    }
    pub async fn maintain(&mut self) -> Option<()> {
        if self.consent.elapsed() >= Duration::from_secs(30) {
            return None;
        }
        if self.checked.elapsed() >= Duration::from_secs(4) {
            self.probe(true).await?;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn consent_requires_a_fresh_matching_response_and_expires() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
        let response = hex::decode(v["success"].as_str().unwrap()).unwrap();
        let id = std::array::from_fn(|i| i as u8);
        let now = Instant::now();
        let mut path = Path {
            socket: Socket::Udp(UdpSocket::bind("127.0.0.1:0").await.unwrap()),
            user: "server:abcd".into(),
            password: "p".repeat(24),
            tie: 123,
            pending: vec![(id, now - Duration::from_secs(6))],
            consent: now,
            checked: now,
        };
        assert!(!path.verify(&response));
        path.pending = vec![(id, now)];
        assert!(path.verify(&response));
        assert!(!path.verify(&response));
        path.consent = now - Duration::from_secs(31);
        assert!(path.maintain().await.is_none());
    }
}
