//! Short-term ICE checks and separate SRTP contexts for the two directions.
use stun::{
    agent::TransactionId,
    attributes::*,
    fingerprint::FINGERPRINT,
    integrity::MessageIntegrity,
    message::{Message, Setter, BINDING_REQUEST, BINDING_SUCCESS},
};
use webrtc_srtp::{
    context::Context,
    option::{srtcp_replay_protection, srtp_replay_protection},
    protection_profile::ProtectionProfile,
};

pub fn context(key: &[u8; 30]) -> Option<Context> {
    Context::new(
        &key[..16],
        &key[16..],
        ProtectionProfile::Aes128CmHmacSha1_80,
        Some(srtp_replay_protection(128)),
        Some(srtcp_replay_protection(128)),
    )
    .ok()
}

pub fn check(
    id: [u8; 12],
    user: &str,
    password: &str,
    udp: bool,
    tie: u64,
    nominate: bool,
) -> Option<Vec<u8>> {
    let mut m = Message::new();
    m.typ = BINDING_REQUEST;
    m.transaction_id = TransactionId(id);
    m.write_header();
    m.add(ATTR_USERNAME, user.as_bytes());
    let priority: u32 = if udp { 0x6effffff } else { 0x5affffff };
    m.add(ATTR_PRIORITY, &priority.to_be_bytes());
    m.add(ATTR_ICE_CONTROLLING, &tie.to_be_bytes());
    if nominate {
        m.add(ATTR_USE_CANDIDATE, &[]);
    }
    MessageIntegrity::new_short_term_integrity(password.into())
        .add_to(&mut m)
        .ok()?;
    FINGERPRINT.add_to(&mut m).ok()?;
    Some(m.raw)
}

pub fn authenticated(data: &[u8], id: [u8; 12], password: &str) -> bool {
    if !(44..=2048).contains(&data.len())
        || !stun::message::is_message(data)
        || 20 + usize::from(u16::from_be_bytes([data[2], data[3]])) != data.len()
    {
        return false;
    }
    let mut m = Message::new();
    if m.unmarshal_binary(data).is_err() || m.typ != BINDING_SUCCESS || m.transaction_id.0 != id {
        return false;
    }
    let mut attrs = m
        .attributes
        .0
        .iter()
        .filter(|a| a.typ == ATTR_MESSAGE_INTEGRITY);
    if attrs.next().map(|a| a.length) != Some(20) || attrs.next().is_some() {
        return false;
    }
    MessageIntegrity::new_short_term_integrity(password.into())
        .check(&mut m)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    fn bytes(v: &Value) -> Vec<u8> {
        hex::decode(v.as_str().unwrap()).unwrap()
    }

    #[test]
    fn linux_sdk_vectors() {
        let v: Value = serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
        let id = std::array::from_fn(|i| i as u8);
        let password = "p".repeat(24);
        assert_eq!(
            check(id, "server:abcd", &password, true, 123, true).unwrap(),
            bytes(&v["request"])
        );
        let success = bytes(&v["success"]);
        assert!(authenticated(&success, id, &password));
        assert!(!authenticated(&success, [1; 12], &password));
        assert!(!authenticated(&success, id, "bad"));
        let key = std::array::from_fn(|i| i as u8);
        let (mut tx, mut rx) = (context(&key).unwrap(), context(&key).unwrap());
        for pair in v["rtp"].as_array().unwrap() {
            let (clear, wire) = (bytes(&pair[0]), bytes(&pair[1]));
            assert_eq!(tx.encrypt_rtp(&clear).unwrap(), wire);
            let mut bad = wire.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert!(rx.decrypt_rtp(&bad).is_err());
            assert_eq!(rx.decrypt_rtp(&wire).unwrap(), clear);
            assert!(rx.decrypt_rtp(&wire).is_err());
        }
        let (clear, wire) = (bytes(&v["rtcp"][0]), bytes(&v["rtcp"][1]));
        assert_eq!(tx.encrypt_rtcp(&clear).unwrap(), wire);
        let mut bad = wire.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(rx.decrypt_rtcp(&bad).is_err());
        assert_eq!(rx.decrypt_rtcp(&wire).unwrap(), clear);
        assert!(rx.decrypt_rtcp(&wire).is_err());
    }
}
