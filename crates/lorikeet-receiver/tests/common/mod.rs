//! A stand-in iPhone, used by the tests and the `fake_iphone` example.
#![allow(dead_code)]

use aes::cipher::{KeyIvInit, StreamCipher as _};
use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use lorikeet_airplay::{new_ctr, video_aes_key_iv, StreamCipher};
use lorikeet_fairplay as fp;
use plist::{Dictionary, Value};
use sha2::{Digest, Sha512};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::{PublicKey, StaticSecret};

type Ctr = ctr::Ctr128BE<aes::Aes128>;

pub struct Phone {
    pub tcp: TcpStream,
    pub cseq: u32,
}

impl Phone {
    pub async fn request(&mut self, method: &str, uri: &str, body: &[u8]) -> (u16, Vec<u8>) {
        self.cseq += 1;
        let req = lorikeet_wire::Request {
            method: method.into(),
            uri: uri.into(),
            headers: vec![],
            body: body.to_vec(),
        };
        self.tcp.write_all(&req.encode(self.cseq)).await.unwrap();
        let mut buf = Vec::new();
        loop {
            if let Some((r, _)) = lorikeet_wire::decode_response(&buf).unwrap() {
                return (r.status, r.body);
            }
            assert!(self.tcp.read_buf(&mut buf).await.unwrap() > 0, "closed");
        }
    }
}

pub fn dict(items: Vec<(&str, Value)>) -> Vec<u8> {
    let d: Dictionary = items.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    let mut out = Vec::new();
    Value::Dictionary(d).to_writer_binary(&mut out).unwrap();
    out
}

pub fn parse(body: &[u8]) -> Dictionary {
    plist::from_bytes(body).unwrap()
}

fn sha16(label: &str, secret: &[u8]) -> [u8; 16] {
    let d = Sha512::new()
        .chain_update(label)
        .chain_update(secret)
        .finalize();
    d[..16].try_into().unwrap()
}

/// Legacy pair-setup and pair-verify; returns the ECDH secret.
pub async fn pair(phone: &mut Phone) -> [u8; 32] {
    let me = SigningKey::from_bytes(&[5; 32]);
    let (s, their_ed) = phone
        .request("POST", "/pair-setup", me.verifying_key().as_bytes())
        .await;
    assert_eq!(s, 200);
    let their_ed = VerifyingKey::from_bytes(&their_ed.try_into().unwrap()).unwrap();
    let eph = StaticSecret::from([9; 32]);
    let my_pub = PublicKey::from(&eph);
    let mut body = vec![1, 0, 0, 0];
    body.extend(my_pub.as_bytes());
    body.extend(me.verifying_key().as_bytes());
    let (s, reply) = phone.request("POST", "/pair-verify", &body).await;
    assert_eq!((s, reply.len()), (200, 96));
    let their_pub = PublicKey::from(<[u8; 32]>::try_from(&reply[..32]).unwrap());
    let secret = eph.diffie_hellman(&their_pub).to_bytes();
    let mut ctr = Ctr::new(
        &sha16("Pair-Verify-AES-Key", &secret).into(),
        &sha16("Pair-Verify-AES-IV", &secret).into(),
    );
    let mut sig = <[u8; 64]>::try_from(&reply[32..]).unwrap();
    ctr.apply_keystream(&mut sig);
    let signed = [their_pub.to_bytes(), my_pub.to_bytes()].concat();
    their_ed
        .verify(&signed, &sig.into())
        .expect("receiver signature");
    let mut sig = me
        .sign(&[my_pub.to_bytes(), their_pub.to_bytes()].concat())
        .to_bytes();
    ctr.apply_keystream(&mut sig);
    let mut body = vec![0, 0, 0, 0];
    body.extend(sig);
    assert_eq!(phone.request("POST", "/pair-verify", &body).await.0, 200);
    secret
}

/// Pairing, FairPlay and both SETUPs, like an iPhone starting Screen Mirroring. Returns the
/// data connection and the video cipher.
pub async fn start_mirroring(p: &mut Phone, name: &str) -> (TcpStream, StreamCipher) {
    let secret = pair(p).await;
    let (mut fps, m1) = fp::fp_setup_phase1();
    let (s, m2) = p.request("POST", "/fp-setup", &m1).await;
    assert_eq!(s, 200);
    let m3 = fp::fp_setup_phase2(&mut fps, &m2).unwrap();
    let (s, m4) = p.request("POST", "/fp-setup", &m3).await;
    assert_eq!(s, 200);
    fp::fp_confirm_m4(&fps, &m3, &m4).unwrap();

    let raw = [7; 16];
    let ekey = fp::encrypt_stream_key(&fps, &raw).unwrap();
    let body = dict(vec![
        ("ekey", Value::Data(ekey.to_vec())),
        ("eiv", Value::Data(vec![1; 16])),
        ("name", name.into()),
        ("timingPort", Value::Integer(9.into())),
        ("timingProtocol", "NTP".into()),
    ]);
    assert_eq!(p.request("SETUP", "rtsp://x/1", &body).await.0, 200);

    let id = 0xfedc_ba98_7654_3210_u64; // iOS ids use the full 64 bits
    let mut stream = Dictionary::new();
    stream.insert("type".into(), Value::Integer(110.into()));
    stream.insert("streamConnectionID".into(), Value::Integer(id.into()));
    let body = dict(vec![(
        "streams",
        Value::Array(vec![Value::Dictionary(stream)]),
    )]);
    let (s, reply) = p.request("SETUP", "rtsp://x/1", &body).await;
    assert_eq!(s, 200);
    let port = parse(&reply)["streams"].as_array().unwrap()[0]
        .as_dictionary()
        .unwrap()["dataPort"]
        .as_unsigned_integer()
        .unwrap() as u16;
    let data = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let shk = fp::derive_stream_master_key(&raw, Some(&secret));
    let (k, iv) = video_aes_key_iv(&shk, id);
    (data, StreamCipher::Ctr(Box::new(new_ctr(&k, &iv))))
}

pub async fn phone(port: u16) -> Phone {
    Phone {
        tcp: TcpStream::connect(("127.0.0.1", port)).await.unwrap(),
        cseq: 0,
    }
}
