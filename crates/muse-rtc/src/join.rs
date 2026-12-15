//! The two Thrift Compact structs used by Linux rtc/join.py. No general Thrift service.
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::{rngs::OsRng, Rng, RngCore};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

use crate::Endpoint;

#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    last: u8,
}
impl Writer {
    fn var(&mut self, mut n: u32) {
        while n >= 128 {
            self.out.push(n as u8 | 128);
            n >>= 7;
        }
        self.out.push(n as u8);
    }
    // All the fields written here increase by at most 15.
    fn field(&mut self, id: u8, kind: u8) {
        self.out.push(((id - self.last) << 4) | kind);
        self.last = id;
    }
    fn int(&mut self, id: u8, n: u32) {
        self.field(id, 5);
        self.var(n << 1);
    }
    fn bytes(&mut self, id: u8, x: impl AsRef<[u8]>) {
        let x = x.as_ref();
        self.field(id, 8);
        self.var(x.len() as u32);
        self.out.extend_from_slice(x);
    }
    fn nested(&mut self, id: u8, child: Writer) {
        self.field(id, 12);
        self.out.extend(child.finish());
    }
    fn finish(mut self) -> Vec<u8> {
        self.out.push(0);
        self.out
    }
}

pub struct Offer {
    pub(crate) client: String,
    pub(crate) password: String,
    pub(crate) key: [u8; 30],
    pub(crate) endpoint: Endpoint,
    pub(crate) id: String,
    transaction: u32,
    pub(crate) payload: Vec<u8>,
}

fn token(n: usize) -> String {
    (0..n)
        .map(|_| OsRng.sample(rand::distributions::Alphanumeric) as char)
        .collect()
}

struct Identity {
    key: String,
    cert: String,
    fingerprint: String,
}
impl Identity {
    fn generate() -> Option<Self> {
        let key = KeyPair::generate().ok()?;
        let mut params = CertificateParams::default();
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, "musegadget");
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(30);
        let cert = params.self_signed(&key).ok()?;
        let digest = Sha256::digest(cert.der());
        let hex = digest
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        Some(Self {
            key: key.serialize_pem(),
            cert: cert.pem(),
            fingerprint: format!("sha-256 {hex}"),
        })
    }
}

impl Offer {
    pub fn new(endpoint: Endpoint, thread: Option<&str>) -> Option<Self> {
        if thread.is_some_and(|t| t.len() > 1024) {
            return None;
        }
        let mut key = [0; 30];
        OsRng.try_fill_bytes(&mut key).ok()?;
        let mut offer = Self {
            endpoint,
            client: token(4),
            password: token(24),
            key,
            id: OsRng
                .gen_range(1_000_000_000u64..10_000_000_000)
                .to_string(),
            transaction: OsRng.gen_range(1..=i32::MAX as u32),
            payload: Vec::new(),
        };
        offer.payload = offer.encode(
            thread,
            &token(16),
            &token(24),
            &Identity::generate()?.fingerprint,
            &Identity::generate()?,
        );
        Some(offer)
    }

    fn encode(
        &self,
        thread: Option<&str>,
        server: &str,
        client_pwd: &str,
        fingerprint: &str,
        identity: &Identity,
    ) -> Vec<u8> {
        let mut header = Writer::default();
        header.bytes(1, &self.id);
        header.int(3, self.transaction);
        let mut secrets = Writer::default();
        secrets.bytes(1, STANDARD.encode(self.key));
        secrets.bytes(2, client_pwd);
        secrets.bytes(3, &self.password);
        secrets.bytes(4, &identity.key);
        let mut params = Writer::default();
        params.int(1, 0);
        params.bytes(2, "");
        params.bytes(3, "");
        if let Some(t) = thread.filter(|t| !t.is_empty()) {
            params.bytes(4, t);
        }
        let mut join = Writer::default();
        join.bytes(1, &self.client);
        join.bytes(2, server);
        join.nested(3, secrets);
        join.bytes(4, fingerprint);
        join.bytes(5, &identity.cert);
        join.bytes(6, format!("{}:{}", self.endpoint.host, self.endpoint.port));
        join.int(8, 1);
        join.int(11, 1); // assistant audio
        join.int(12, 2); // assistant video
        join.int(13, self.endpoint.vip);
        join.field(14, 2);
        join.bytes(16, params.finish());
        let mut body = Writer::default();
        body.nested(1, join);
        let mut out = header.finish();
        out.extend(body.finish());
        out
    }

    pub fn payload_b64(&self) -> String {
        STANDARD.encode(&self.payload)
    }
    pub fn answer(&self, encoded: &str) -> Option<Answer> {
        if encoded.len() > 21848 {
            return None;
        }
        self.parse(&STANDARD.decode(encoded).ok()?)
    }

    fn parse(&self, data: &[u8]) -> Option<Answer> {
        if data.len() > 16384 {
            return None;
        }
        let mut r = Reader(data);
        let head = r.fields(1)?;
        if head.iter().any(|(id, v)| match id {
            1 => v.bytes() != Some(self.id.as_bytes()),
            3 => v.int() != Some(i64::from(self.transaction)),
            4 => v.int() != Some(200),
            _ => false,
        }) {
            return None;
        }
        let body = r.fields(1)?;
        if !r.0.is_empty() {
            return None;
        }
        let Field::Struct(fields) = get(&body, 2)? else {
            return None;
        };
        let ufrag = std::str::from_utf8(get(fields, 1)?.bytes()?).ok()?;
        if ufrag.is_empty()
            || ufrag.len() > 256
            || !ufrag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
        {
            return None;
        }
        let mut ips = Vec::new();
        for id in [2, 3] {
            if let Some(f) = get(fields, id) {
                let s = std::str::from_utf8(f.bytes()?).ok()?;
                if !s.is_empty() {
                    let ip: std::net::IpAddr = s.parse().ok()?;
                    if (id == 2) != ip.is_ipv4() || !crate::allowed(ip) {
                        return None;
                    }
                    ips.push(ip);
                }
            }
        }
        Some(Answer {
            ufrag: ufrag.to_owned(),
            ips,
        })
    }
}

pub struct Answer {
    pub(crate) ufrag: String,
    pub(crate) ips: Vec<std::net::IpAddr>,
}

type Fields<'a> = Vec<(i64, Field<'a>)>;
enum Field<'a> {
    Bytes(&'a [u8]),
    Int(i64),
    Struct(Fields<'a>),
    Other,
}
impl<'a> Field<'a> {
    fn bytes(&self) -> Option<&'a [u8]> {
        if let Self::Bytes(b) = self {
            Some(b)
        } else {
            None
        }
    }
    fn int(&self) -> Option<i64> {
        if let Self::Int(i) = self {
            Some(*i)
        } else {
            None
        }
    }
}
fn get<'a>(fields: &'a Fields<'a>, id: i64) -> Option<&'a Field<'a>> {
    fields.iter().find(|f| f.0 == id).map(|f| &f.1)
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (part, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(part)
    }
    fn byte(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }
    fn var(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..=63).step_by(7) {
            let b = self.byte()?;
            if shift == 63 && b > 1 {
                return None;
            }
            n |= u64::from(b & 127) << shift;
            if b < 128 {
                return Some(n);
            }
        }
        None
    }
    fn int(&mut self) -> Option<i64> {
        let n = self.var()?;
        Some((n >> 1) as i64 ^ -((n & 1) as i64))
    }
    fn fields(&mut self, depth: u8) -> Option<Fields<'a>> {
        if depth > 8 {
            return None;
        }
        let mut fields = vec![];
        let mut last = 0i64;
        loop {
            let h = self.byte()?;
            if h == 0 {
                return Some(fields);
            }
            let id = if h >> 4 == 0 {
                self.int()?
            } else {
                last.checked_add(i64::from(h >> 4))?
            };
            if !(1..=32767).contains(&id) || fields.len() >= 128 || get(&fields, id).is_some() {
                return None;
            }
            last = id;
            let v = match h & 15 {
                1 | 2 => Field::Other,
                3 => Field::Int(i64::from(self.byte()?)),
                4..=6 => Field::Int(self.int()?),
                7 => {
                    self.take(8)?;
                    Field::Other
                }
                8 => {
                    let len = usize::try_from(self.var()?).ok()?;
                    Field::Bytes(self.take(len)?)
                }
                12 => Field::Struct(self.fields(depth + 1)?),
                _ => return None,
            };
            fields.push((id, v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdk_join_and_bounded_answer() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
        let offer = Offer {
            client: "abcd".into(),
            password: "p".repeat(24),
            key: std::array::from_fn(|i| i as u8),
            id: "1000000001".into(),
            transaction: 42,
            payload: vec![],
            endpoint: Endpoint {
                host: "media.example".into(),
                port: 1234,
                vip: 8,
            },
        };
        let bytes = offer.encode(
            Some("thread"),
            &"s".repeat(16),
            &"c".repeat(24),
            "fingerprint",
            &Identity {
                key: "key".into(),
                cert: "cert".into(),
                fingerprint: String::new(),
            },
        );
        assert_eq!(hex::encode(bytes), v["join"]);
        let answer = hex::decode(v["answer"].as_str().unwrap()).unwrap();
        assert_eq!(offer.parse(&answer).unwrap().ufrag, "server");
        for i in 0..answer.len() {
            assert!(offer.parse(&answer[..i]).is_none());
        }
        assert!(offer.parse(&[0x1c; 9]).is_none());
        assert!(offer.parse(&[0; 16385]).is_none());
    }
}
