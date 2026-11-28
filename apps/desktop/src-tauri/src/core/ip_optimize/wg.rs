//! / §4.5 · WireGuard 握手(只做「发起 + 验回应」,用来扫 WARP 端点)。
//!
//! 照 WireGuard 白皮书 §5.4 的 Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s 写:发起消息 148 字节,回应 92 字节。
//! ⭐ **判定只认认证通过的回应**(§4.3):类型 = 2、长度 92、接收方编号对上我们的发送方编号、MAC1 校验通过,
//! 而且能用我们这次的临时私钥推出会话密钥、把回应里那段空载荷解开。Cookie 回应(服务端过载)单独计数,
//! 不算通也不算不通;其余 UDP 包忽略。
//!
//! WARP 的 `reserved` 三个字节(账号的 `client_id`)写在消息头的保留位上 —— Cloudflare 靠它认账号。
//! ⭐ 这三个字节**不在 MAC1 的计算范围里** —— 按 reserved 为 0 算 MAC1,算完再写入;
//! 收到回应先把它们清 0 再验(与 wireguard-go 的 reserved 补丁、mihomo 一致)。1.22.0 先写后算 ⇒
//! Cloudflare 验 MAC1 不过、静默丢弃 ⇒ WARP 页找端口一步全部无回应。
//!
//! 密码学原语:X25519 与 ChaCha20-Poly1305 用 aws-lc-rs(与 rustls 同一份),BLAKE2s 用 RustCrypto `blake2`。

use aws_lc_rs::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use aws_lc_rs::agreement::{self, PrivateKey, UnparsedPublicKey, X25519};
use blake2::digest::{Digest as _, Mac as _};
use blake2::Blake2s256;

type MacBlake2s128 = blake2::Blake2sMac<blake2::digest::consts::U16>;
type HmacBlake2s = hmac::SimpleHmac<Blake2s256>;

const CONSTRUCTION: &[u8] = b"Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s";
const IDENTIFIER: &[u8] = b"WireGuard v1 zx2c4 Jason@zx2c4.com";
const LABEL_MAC1: &[u8] = b"mac1----";

/// 发起消息长度。
pub(crate) const INITIATION_LEN: usize = 148;
/// 回应消息长度。
pub(crate) const RESPONSE_LEN: usize = 92;
/// Cookie 回应长度。
pub(crate) const COOKIE_LEN: usize = 64;
/// 发起消息里 MAC1 之前的长度。
const INIT_MAC1_AT: usize = 116;
/// 回应消息里 MAC1 之前的长度。
const RESP_MAC1_AT: usize = 60;

fn hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Blake2s256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn mac(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    // 32 字节的键对 BLAKE2s 永远合法;万一构造失败就给全零,只会让校验失败,不会误判通过。
    MacBlake2s128::new_from_slice(key).map_or([0u8; 16], |mut m| {
        m.update(data);
        m.finalize().into_bytes().into()
    })
}

fn hmac(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    HmacBlake2s::new_from_slice(key).map_or([0u8; 32], |mut m| {
        for p in parts {
            m.update(p);
        }
        m.finalize().into_bytes().into()
    })
}

/// KDF:τ0 = HMAC(key, input);τ1 = HMAC(τ0, 0x1);τi = HMAC(τ0, τ(i-1) ‖ i)。
fn kdf<const N: usize>(key: &[u8; 32], input: &[u8]) -> [[u8; 32]; N] {
    let t0 = hmac(key, &[input]);
    let mut out = [[0u8; 32]; N];
    let mut prev: Option<[u8; 32]> = None;
    for (i, slot) in out.iter_mut().enumerate() {
        let counter = [u8::try_from(i + 1).unwrap_or(u8::MAX)];
        let next = match prev {
            None => hmac(&t0, &[&counter]),
            Some(p) => hmac(&t0, &[&p, &counter]),
        };
        *slot = next;
        prev = Some(next);
    }
    out
}

fn dh(private: &PrivateKey, public: &[u8; 32]) -> Option<[u8; 32]> {
    agreement::agree(
        private,
        UnparsedPublicKey::new(&X25519, public),
        (),
        |secret| <[u8; 32]>::try_from(secret).map_err(drop),
    )
    .ok()
}

fn public_of(private: &PrivateKey) -> Option<[u8; 32]> {
    let pk = private.compute_public_key().ok()?;
    <[u8; 32]>::try_from(pk.as_ref()).ok()
}

fn aead_key(key: &[u8; 32]) -> Option<LessSafeKey> {
    UnboundKey::new(&CHACHA20_POLY1305, key)
        .ok()
        .map(LessSafeKey::new)
}

/// 计数器为 0 的 AEAD 加密(握手里每把键只用一次)。
fn seal(key: &[u8; 32], plain: &[u8], aad: &[u8; 32]) -> Option<Vec<u8>> {
    let mut buf = plain.to_vec();
    aead_key(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key([0u8; 12]),
            Aad::from(aad),
            &mut buf,
        )
        .ok()?;
    Some(buf)
}

fn open(key: &[u8; 32], sealed: &[u8], aad: &[u8; 32]) -> Option<Vec<u8>> {
    let mut buf = sealed.to_vec();
    let plain = aead_key(key)?
        .open_in_place(
            Nonce::assume_unique_for_key([0u8; 12]),
            Aad::from(aad),
            &mut buf,
        )
        .ok()?
        .to_vec();
    Some(plain)
}

/// TAI64N:`2^62 + 10 + 秒`(大端 8 字节)‖ 纳秒(大端 4 字节)。同一进程里**严格递增** ——
/// 服务端对同一把钥匙只收时间戳更大的发起消息(防重放),扫描时同一把测速钥匙连发很多次。
fn tai64n() -> [u8; 12] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| {
            d.as_secs()
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::from(d.subsec_nanos()))
        })
        .unwrap_or(0);
    let mut stamp = now;
    // 新工具链把 `fetch_update` 标为已改名(`try_update`);项目最低版本 1.92 还没有 `try_update`。
    #[allow(deprecated)]
    let _ = LAST.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |last| {
        stamp = now.max(last.saturating_add(1));
        Some(stamp)
    });
    let secs = 0x4000_0000_0000_000a_u64.saturating_add(stamp / 1_000_000_000);
    let nanos = u32::try_from(stamp % 1_000_000_000).unwrap_or(0);
    let mut out = [0u8; 12];
    out[..8].copy_from_slice(&secs.to_be_bytes());
    out[8..].copy_from_slice(&nanos.to_be_bytes());
    out
}

/// 一把 WireGuard 静态钥匙(本机)与对端公钥、`reserved`。
pub(crate) struct Peer {
    pub static_private: [u8; 32],
    pub peer_public: [u8; 32],
    pub reserved: [u8; 3],
}

/// 一次发起:发出去的字节 + 验回应要用的状态。
pub(crate) struct Initiation {
    pub packet: [u8; INITIATION_LEN],
    sender: u32,
    chain: [u8; 32],
    hash: [u8; 32],
    ephemeral: PrivateKey,
    static_private: [u8; 32],
    static_public: [u8; 32],
}

/// 收到的东西是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reply {
    /// 认证通过的握手回应。
    Valid,
    /// Cookie 回应(服务端过载):不算通也不算不通。
    Cookie,
    /// 与这次握手无关、或校验不过。
    Unrelated,
}

/// ⭐ 造一条发起消息。`ephemeral` 只在测试里给(固定临时钥匙才能与独立实现逐字节对照)。
pub(crate) fn initiate(
    peer: &Peer,
    sender: u32,
    ephemeral: Option<[u8; 32]>,
) -> Option<Initiation> {
    let static_key = PrivateKey::from_private_key(&X25519, &peer.static_private).ok()?;
    let static_public = public_of(&static_key)?;
    let ephemeral = match ephemeral {
        Some(bytes) => PrivateKey::from_private_key(&X25519, &bytes).ok()?,
        None => PrivateKey::generate(&X25519).ok()?,
    };
    let ephemeral_public = public_of(&ephemeral)?;

    let mut chain = hash(&[CONSTRUCTION]);
    let mut h = hash(&[&chain, IDENTIFIER]);
    h = hash(&[&h, &peer.peer_public]);
    let [c] = kdf::<1>(&chain, &ephemeral_public);
    chain = c;
    h = hash(&[&h, &ephemeral_public]);
    let [c, k] = kdf::<2>(&chain, &dh(&ephemeral, &peer.peer_public)?);
    chain = c;
    let enc_static = seal(&k, &static_public, &h)?;
    h = hash(&[&h, &enc_static]);
    let [c, k] = kdf::<2>(&chain, &dh(&static_key, &peer.peer_public)?);
    chain = c;
    let enc_time = seal(&k, &tai64n(), &h)?;
    h = hash(&[&h, &enc_time]);

    let mut packet = [0u8; INITIATION_LEN];
    packet[0] = 1;
    // reserved(1..4)此时留 0:MAC1 按 0 计算,算完再写(见模块文档)。
    packet[4..8].copy_from_slice(&sender.to_le_bytes());
    packet[8..40].copy_from_slice(&ephemeral_public);
    packet.get_mut(40..88)?.copy_from_slice(&enc_static);
    packet.get_mut(88..116)?.copy_from_slice(&enc_time);
    let mac1 = mac(
        &hash(&[LABEL_MAC1, &peer.peer_public]),
        &packet[..INIT_MAC1_AT],
    );
    packet[INIT_MAC1_AT..INIT_MAC1_AT + 16].copy_from_slice(&mac1);
    packet[1..4].copy_from_slice(&peer.reserved);
    Some(Initiation {
        packet,
        sender,
        chain,
        hash: h,
        ephemeral,
        static_private: peer.static_private,
        static_public,
    })
}

impl Initiation {
    /// ⭐ 验一个收到的 UDP 包(§4.3 的判定)。
    pub(crate) fn check(&self, packet: &[u8]) -> Reply {
        match (packet.first(), packet.len()) {
            (Some(3), COOKIE_LEN) => {
                // cookie 回应的接收方编号在 4..8
                return if packet.get(4..8) == Some(&self.sender.to_le_bytes()[..]) {
                    Reply::Cookie
                } else {
                    Reply::Unrelated
                };
            }
            (Some(2), RESPONSE_LEN) => {}
            _ => return Reply::Unrelated,
        }
        if self.validate_response(packet).is_some() {
            Reply::Valid
        } else {
            Reply::Unrelated
        }
    }

    fn validate_response(&self, packet: &[u8]) -> Option<()> {
        let receiver = u32::from_le_bytes(packet.get(8..12)?.try_into().ok()?);
        if receiver != self.sender {
            return None;
        }
        // 回应的 reserved 同样不在 MAC1 里:清 0 后再验。
        let mut covered: [u8; RESP_MAC1_AT] = packet.get(..RESP_MAC1_AT)?.try_into().ok()?;
        covered.get_mut(1..4)?.fill(0);
        let mac1 = mac(&hash(&[LABEL_MAC1, &self.static_public]), &covered);
        if packet.get(RESP_MAC1_AT..RESP_MAC1_AT + 16)? != mac1 {
            return None;
        }
        let responder_ephemeral: [u8; 32] = packet.get(12..44)?.try_into().ok()?;
        let static_key = PrivateKey::from_private_key(&X25519, &self.static_private).ok()?;
        let [c] = kdf::<1>(&self.chain, &responder_ephemeral);
        let h = hash(&[&self.hash, &responder_ephemeral]);
        let [c] = kdf::<1>(&c, &dh(&self.ephemeral, &responder_ephemeral)?);
        let [c] = kdf::<1>(&c, &dh(&static_key, &responder_ephemeral)?);
        let [_, tau, k] = kdf::<3>(&c, &[0u8; 32]);
        let h = hash(&[&h, &tau]);
        open(&k, packet.get(44..60)?, &h).map(|_| ())
    }
}

/// 生成一对 WireGuard 钥匙(私钥 32 字节,公钥 32 字节)。
pub(crate) fn generate_keypair() -> Option<([u8; 32], [u8; 32])> {
    let mut private = [0u8; 32];
    for b in &mut private {
        *b = rand::random::<u8>();
    }
    // X25519 的标准钳位(内核与服务端都会再钳一次;写盘时就是钳好的值,与 wgcf 等工具一致)。
    private[0] &= 248;
    private[31] = (private[31] & 127) | 64;
    let key = PrivateKey::from_private_key(&X25519, &private).ok()?;
    Some((private, public_of(&key)?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// 测试里的「服务端」:按白皮书写的回应方,与发起方共用原语但走另一半流程。
    fn respond(
        init: &[u8; INITIATION_LEN],
        server_private: &[u8; 32],
        reserved: [u8; 3],
    ) -> Option<[u8; RESPONSE_LEN]> {
        let server = PrivateKey::from_private_key(&X25519, server_private).ok()?;
        let server_public = public_of(&server)?;
        // 验 MAC1:与 Cloudflare 一样先把 reserved 清 0
        let mut covered = *init;
        covered[1..4].fill(0);
        let mac1 = mac(
            &hash(&[LABEL_MAC1, &server_public]),
            &covered[..INIT_MAC1_AT],
        );
        if init[INIT_MAC1_AT..INIT_MAC1_AT + 16] != mac1 {
            return None;
        }
        let ei: [u8; 32] = init[8..40].try_into().ok()?;
        let mut c = hash(&[CONSTRUCTION]);
        let mut h = hash(&[&c, IDENTIFIER]);
        h = hash(&[&h, &server_public]);
        let [c1] = kdf::<1>(&c, &ei);
        c = c1;
        h = hash(&[&h, &ei]);
        let [c2, k] = kdf::<2>(&c, &dh(&server, &ei)?);
        c = c2;
        let spub_i: [u8; 32] = open(&k, &init[40..88], &h)?.try_into().ok()?;
        h = hash(&[&h, &init[40..88]]);
        let [c3, k] = kdf::<2>(&c, &dh(&server, &spub_i)?);
        c = c3;
        open(&k, &init[88..116], &h)?;
        h = hash(&[&h, &init[88..116]]);
        // 回应
        let er = PrivateKey::generate(&X25519).ok()?;
        let er_pub = public_of(&er)?;
        let [c4] = kdf::<1>(&c, &er_pub);
        h = hash(&[&h, &er_pub]);
        let [c5] = kdf::<1>(&c4, &dh(&er, &ei)?);
        let [c6] = kdf::<1>(&c5, &dh(&er, &spub_i)?);
        let [_, tau, k] = kdf::<3>(&c6, &[0u8; 32]);
        h = hash(&[&h, &tau]);
        let empty = seal(&k, &[], &h)?;
        let mut out = [0u8; RESPONSE_LEN];
        out[0] = 2;
        out[4..8].copy_from_slice(&7u32.to_le_bytes());
        out[8..12].copy_from_slice(&init[4..8]);
        out[12..44].copy_from_slice(&er_pub);
        out[44..60].copy_from_slice(&empty);
        let mac1 = mac(&hash(&[LABEL_MAC1, &spub_i]), &out[..RESP_MAC1_AT]);
        out[RESP_MAC1_AT..RESP_MAC1_AT + 16].copy_from_slice(&mac1);
        // reserved 在 MAC1 算完之后才写
        out[1..4].copy_from_slice(&reserved);
        Some(out)
    }

    fn setup() -> (Peer, [u8; 32]) {
        let (server_private, server_public) = generate_keypair().unwrap();
        let (client_private, _) = generate_keypair().unwrap();
        (
            Peer {
                static_private: client_private,
                peer_public: server_public,
                reserved: [60, 189, 175],
            },
            server_private,
        )
    }

    /// ⭐ 发起 → 回应方能验、能解;回应 → 发起方认作「认证通过」。
    #[test]
    fn a_full_handshake_round_trips() {
        let (peer, server_private) = setup();
        let init = initiate(&peer, 0x1234_5678, None).unwrap();
        assert_eq!(&init.packet[1..4], &[60, 189, 175], "reserved 写在保留位上");
        let resp = respond(&init.packet, &server_private, peer.reserved).expect("回应方必须认得出");
        assert_eq!(init.check(&resp), Reply::Valid);
    }

    /// ⭐⭐ MAC1 按 reserved 为 0 计算,reserved 在算完之后才写(Cloudflare 先清 0 再验)。
    /// ⛔ 回写对照:先写 reserved 再算 MAC1(1.22.0 的写法)⇒ 本条变红;
    /// 验回应时不清 0 ⇒ `a_full_handshake_round_trips` 变红(测试回应方也按 Cloudflare 的做法写 reserved)。
    #[test]
    fn reserved_bytes_are_outside_mac1() {
        let (peer, _) = setup();
        let init = initiate(&peer, 1, None).unwrap();
        assert_eq!(&init.packet[1..4], &peer.reserved);
        let key = hash(&[LABEL_MAC1, &peer.peer_public]);
        let mut covered = init.packet;
        covered[1..4].fill(0);
        let sent = &init.packet[INIT_MAC1_AT..INIT_MAC1_AT + 16];
        assert_eq!(
            sent,
            mac(&key, &covered[..INIT_MAC1_AT]),
            "MAC1 按 reserved = 0 计算"
        );
        assert_ne!(
            sent,
            mac(&key, &init.packet[..INIT_MAC1_AT]),
            "reserved 非 0 时两种算法结果必须不同,否则本条测不出顺序"
        );
    }

    /// ⭐⭐ 只认认证通过的回应:换了接收方编号、改一个字节、别人的握手、长度不对,都不算通。
    /// ⛔ 回写对照:`check` 只看类型与长度 ⇒ 第二、三条变红。
    #[test]
    fn only_an_authenticated_reply_counts() {
        let (peer, server_private) = setup();
        let init = initiate(&peer, 42, None).unwrap();
        let resp = respond(&init.packet, &server_private, peer.reserved).unwrap();
        let mut wrong_receiver = resp;
        wrong_receiver[8] ^= 1;
        assert_eq!(init.check(&wrong_receiver), Reply::Unrelated);
        let mut tampered = resp;
        tampered[50] ^= 1;
        assert_eq!(
            init.check(&tampered),
            Reply::Unrelated,
            "空载荷的认证标签被改 ⇒ 解不开"
        );
        let other = initiate(&peer, 42, None).unwrap();
        assert_eq!(
            other.check(&resp),
            Reply::Unrelated,
            "同编号、另一次握手(临时钥匙不同)⇒ 推不出同一把键"
        );
        assert_eq!(init.check(&resp[..91]), Reply::Unrelated);
        assert_eq!(init.check(&[]), Reply::Unrelated);
    }

    #[test]
    fn a_cookie_reply_for_us_is_counted_separately() {
        let (peer, _) = setup();
        let init = initiate(&peer, 9, None).unwrap();
        let mut cookie = [0u8; COOKIE_LEN];
        cookie[0] = 3;
        cookie[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(init.check(&cookie), Reply::Cookie);
        cookie[4] = 8;
        assert_eq!(init.check(&cookie), Reply::Unrelated);
    }

    /// 服务端只收时间戳更大的发起消息 ⇒ 同一进程里必须严格递增。
    #[test]
    fn timestamps_strictly_increase() {
        let a = tai64n();
        let b = tai64n();
        assert!(b > a);
    }

    /// ⭐⭐ 与**独立实现**交叉核对(本机手动跑:设 `WG_RESPONDER` = 纯 Python 回应方脚本的路径,
    /// `cargo test --release --lib -- --ignored cross_check_with_an_independent_responder`)。
    /// 那份脚本按 RFC 7748 / RFC 8439 另写 X25519 与 ChaCha20-Poly1305(先过 RFC 的测试向量),按白皮书写回应方:
    /// 它必须认得出我们的发起消息、解出我们的静态公钥;它造的回应我们必须认作「认证通过」。
    /// 只用同一套原语互验(上面那几条)证明不了与真实服务端互通 —— 两边一起写错也会全绿。
    #[test]
    #[ignore = "manual: needs python and the independent responder script (WG_RESPONDER)"]
    fn cross_check_with_an_independent_responder() {
        let script = std::env::var("WG_RESPONDER").unwrap();
        let (peer, server_private) = setup();
        let init = initiate(&peer, 0xA1B2_C3D4, None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.json");
        let output = dir.path().join("out.json");
        std::fs::write(
            &input,
            serde_json::json!({
                "server_private": hex::encode(server_private),
                "initiation": hex::encode(init.packet),
            })
            .to_string(),
        )
        .unwrap();
        let status = std::process::Command::new("python")
            .args(["-I", &script])
            .arg(&input)
            .arg(&output)
            .status()
            .unwrap();
        assert!(status.success(), "responder script failed to run");
        let out: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&output).unwrap()).unwrap();
        assert_eq!(
            out["ok"], true,
            "independent responder rejected our initiation: {}",
            out["error"]
        );
        let client_private = PrivateKey::from_private_key(&X25519, &peer.static_private).unwrap();
        assert_eq!(
            out["client_public"].as_str().unwrap(),
            hex::encode(public_of(&client_private).unwrap()),
            "the responder decrypted a different static key"
        );
        let resp = hex::decode(out["response"].as_str().unwrap()).unwrap();
        assert_eq!(
            init.check(&resp),
            Reply::Valid,
            "we did not authenticate the independent response"
        );
    }

    #[test]
    fn keypairs_are_clamped_and_distinct() {
        let (a, pa) = generate_keypair().unwrap();
        let (b, _) = generate_keypair().unwrap();
        assert_ne!(a, b);
        assert_eq!(a[0] & 7, 0);
        assert_eq!(a[31] & 128, 0);
        assert_eq!(a[31] & 64, 64);
        assert_ne!(pa, [0u8; 32]);
    }
}
