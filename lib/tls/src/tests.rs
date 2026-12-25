// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Tests: the key schedule and records against RFC 8448's trace of a whole handshake (taken
//! from the RFC's text by a script), so every derived secret, key and IV, and the server's
//! encrypted flight, are checked against an independent implementation's values.

use crate::keys;
use crate::record::{Protection, content};
use crate::suite::Suite;
use pbr_crypto::sha2::Sha256;
use std::string::String;
use std::vec::Vec;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| std::format!("{x:02x}")).collect()
}

/// RFC 8448, section 3.
const CLIENT_X25519_PRIVATE: &str =
    "49af42ba7f7994852d713ef2784bcbcaa7911de26adc5642cb634540e7ea5005";
/// RFC 8448, section 3.
const CLIENT_HELLO: &str = "010000c00303cb34ecb1e78163ba1c38c6dacb196a6dffa21a8d9912ec18a2ef6283024dece7000006130113031302010000910000000b0009000006736572766572ff01000100000a00140012001d0017001800190100010101020103010400230000003300260024001d002099381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529aaf2c002b0003020304000d0020001e040305030603020308040805080604010501060102010402050206020202002d00020101001c00024001";
/// RFC 8448, section 3.
const SERVER_HELLO: &str = "020000560303a6af06a4121860dc5e6e60249cd34c95930c8ac5cb1434dac155772ed3e2692800130100002e00330024001d0020c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f002b00020304";
/// RFC 8448, section 3.
const SHARED_SECRET: &str = "8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d";
/// RFC 8448, section 3.
const HANDSHAKE_SECRET: &str = "1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac";
/// RFC 8448, section 3.
const CLIENT_HS_TRAFFIC: &str = "b3eddb126e067f35a780b3abf45e2d8f3b1a950738f52e9600746a0e27a55a21";
/// RFC 8448, section 3.
const SERVER_HS_TRAFFIC: &str = "b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38";
/// RFC 8448, section 3.
const MASTER_SECRET: &str = "18df06843d13a08bf2a449844c5f8a478001bc4d4c627984d5a41da8d0402919";
/// RFC 8448, section 3.
const SERVER_HS_KEY: &str = "3fce516009c21727d0f2e4e86ee403bc";
/// RFC 8448, section 3.
const SERVER_HS_IV: &str = "5d313eb2671276ee13000b30";
/// RFC 8448, section 3.
const CLIENT_AP_TRAFFIC: &str = "9e40646ce79a7f9dc05af8889bce6552875afa0b06df0087f792ebb7c17504a5";
/// RFC 8448, section 3.
const SERVER_AP_TRAFFIC: &str = "a11af9f05531f856ad47116b45a950328204b4f44bfb6b3a4b4f1f3fcb631643";
/// RFC 8448, section 3.
const SERVER_FLIGHT_PLAINTEXT: &str = "080000240022000a00140012001d00170018001901000101010201030104001c00024001000000000b0001b9000001b50001b0308201ac30820115a003020102020102300d06092a864886f70d01010b0500300e310c300a06035504031303727361301e170d3136303733303031323335395a170d3236303733303031323335395a300e310c300a0603550403130372736130819f300d06092a864886f70d010101050003818d0030818902818100b4bb498f8279303d980836399b36c6988c0c68de55e1bdb826d3901a2461eafd2de49a91d015abbc9a95137ace6c1af19eaa6af98c7ced43120998e187a80ee0ccb0524b1b018c3e0b63264d449a6d38e22a5fda430846748030530ef0461c8ca9d9efbfae8ea6d1d03e2bd193eff0ab9a8002c47428a6d35a8d88d79f7f1e3f0203010001a31a301830090603551d1304023000300b0603551d0f0404030205a0300d06092a864886f70d01010b05000381810085aad2a0e5b9276b908c65f73a7267170618a54c5f8a7b337d2df7a594365417f2eae8f8a58c8f8172f9319cf36b7fd6c55b80f21a03015156726096fd335e5e67f2dbf102702e608ccae6bec1fc63a42a99be5c3eb7107c3c54e9b9eb2bd5203b1c3b84e0a8b2f759409ba3eac9d91d402dcc0cc8f8961229ac9187b42b4de100000f000084080400805a747c5d88fa9bd2e55ab085a61015b7211f824cd484145ab3ff52f1fda8477b0b7abc90db78e2d33a5c141a078653fa6bef780c5ea248eeaaa785c4f394cab6d30bbe8d4859ee511f602957b15411ac027671459e46445c9ea58c181e818e95b8c3fb0bf3278409d3be152a3da5043e063dda65cdf5aea20d53dfacd42f74f3140000209b9b141d906337fbd2cbdce71df4deda4ab42c309572cb7fffee5454b78f0718";
/// RFC 8448, section 3.
const SERVER_FLIGHT_RECORD: &str = "17030302a2d1ff334a56f5bff6594a07cc87b580233f500f45e489e7f33af35edf7869fcf40aa40aa2b8ea73f848a7ca07612ef9f945cb960b4068905123ea78b111b429ba9191cd05d2a389280f526134aadc7fc78c4b729df828b5ecf7b13bd9aefb0e57f271585b8ea9bb355c7c79020716cfb9b1183ef3ab20e37d57a6b9d7477609aee6e122a4cf51427325250c7d0e509289444c9b3a648f1d71035d2ed65b0e3cdd0cbae8bf2d0b227812cbb360987255cc744110c453baa4fcd610928d809810e4b7ed1a8fd991f06aa6248204797e36a6a73b70a2559c09ead686945ba246ab66e5edd8044b4c6de3fcf2a89441ac66272fd8fb330ef8190579b3684596c960bd596eea520a56a8d650f563aad27409960dca63d3e688611ea5e22f4415cf9538d51a200c27034272968a264ed6540c84838d89f72c24461aad6d26f59ecaba9acbbb317b66d902f4f292a36ac1b639c637ce343117b659622245317b49eeda0c6258f100d7d961ffb138647e92ea330faeea6dfa31c7a84dc3bd7e1b7a6c7178af36879018e3f252107f243d243dc7339d5684c8b0378bf30244da8c87c843f5e56eb4c5e8280a2b48052cf93b16499a66db7cca71e4599426f7d461e66f99882bd89fc50800becca62d6c74116dbd2972fda1fa80f85df881edbe5a37668936b335583b599186dc5c6918a396fa48a181d6b6fa4f9d62d513afbb992f2b992f67f8afe67f76913fa388cb5630c8ca01e0c65d11c66a1e2ac4c85977b7c7a6999bbf10dc35ae69f5515614636c0b9b68c19ed2e31c0b3b66763038ebba42f3b38edc0399f3a9f23faa63978c317fc9fa66a73f60f0504de93b5b845e275592c12335ee340bbc4fddd502784016e4b3be7ef04dda49f4b440a30cb5d2af939828fd4ae3794e44f94df5a631ede42c1719bfdabf0253fe5175be898e750edc53370d2b";

const S: Suite = Suite::Aes128GcmSha256;

#[test]
fn the_key_schedule_is_rfc8448s() {
    let hs = keys::handshake_secret(S, &unhex(SHARED_SECRET));
    assert_eq!(hex(&hs), HANDSHAKE_SECRET);
    let mut t = unhex(CLIENT_HELLO);
    t.extend(unhex(SERVER_HELLO));
    let ch_sh = Sha256::digest(&t);
    assert_eq!(hex(&keys::derive_secret(S, &hs, b"c hs traffic", &ch_sh)), CLIENT_HS_TRAFFIC);
    let s_hs = keys::derive_secret(S, &hs, b"s hs traffic", &ch_sh);
    assert_eq!(hex(&s_hs), SERVER_HS_TRAFFIC);
    let (key, iv) = keys::traffic_keys(S, &s_hs);
    assert_eq!((hex(&key), hex(&iv)), (String::from(SERVER_HS_KEY), String::from(SERVER_HS_IV)));
    let master = keys::master_secret(S, &hs);
    assert_eq!(hex(&master), MASTER_SECRET);
    t.extend(unhex(SERVER_FLIGHT_PLAINTEXT));
    let through_finished = Sha256::digest(&t);
    assert_eq!(
        hex(&keys::derive_secret(S, &master, b"c ap traffic", &through_finished)),
        CLIENT_AP_TRAFFIC
    );
    assert_eq!(
        hex(&keys::derive_secret(S, &master, b"s ap traffic", &through_finished)),
        SERVER_AP_TRAFFIC
    );
}

#[test]
fn rfc8448s_key_exchange() {
    // The server's X25519 share is in its ServerHello's key_share extension (type 0x0033,
    // group 0x001d, 32 bytes); the client's private key with it gives the shared secret.
    let sh = unhex(SERVER_HELLO);
    let at =
        sh.windows(8).position(|w| w == [0x00, 0x33, 0x00, 0x24, 0x00, 0x1d, 0x00, 0x20]).unwrap();
    let server: [u8; 32] = sh[at + 8..at + 40].try_into().unwrap();
    let client = pbr_crypto::x25519::SecretKey::from_bytes(
        &unhex(CLIENT_X25519_PRIVATE).try_into().unwrap(),
    );
    assert_eq!(hex(&client.agree(&server).unwrap()), SHARED_SECRET);
}

#[test]
fn rfc8448s_encrypted_flight_decrypts() {
    let mut p = Protection::new(S, &unhex(SERVER_HS_KEY), &unhex(SERVER_HS_IV)).unwrap();
    let record = unhex(SERVER_FLIGHT_RECORD);
    let header: [u8; 5] = record[..5].try_into().unwrap();
    let mut body = record[5..].to_vec();
    let (kind, len) = p.open(&header, &mut body).unwrap();
    assert_eq!(kind, content::HANDSHAKE);
    assert_eq!(hex(&body[..len]), SERVER_FLIGHT_PLAINTEXT);
    // And sealing it again with a fresh count gives the same record.
    let mut again = Protection::new(S, &unhex(SERVER_HS_KEY), &unhex(SERVER_HS_IV)).unwrap();
    let mut out = Vec::new();
    again.seal(content::HANDSHAKE, &unhex(SERVER_FLIGHT_PLAINTEXT), &mut out);
    assert_eq!(hex(&out), SERVER_FLIGHT_RECORD);
    // A changed byte doesn't authenticate.
    let mut bent = record[5..].to_vec();
    bent[40] ^= 1;
    let mut q = Protection::new(S, &unhex(SERVER_HS_KEY), &unhex(SERVER_HS_IV)).unwrap();
    assert!(q.open(&header, &mut bent).is_err());
}

// ---- the client against OpenSSL's server ------------------------------------------------------

use crate::client::{Client, Config, Error, WebPki};
use pbr_x509::cert::Certificate;
use pbr_x509::path::{Error as PathError, TrustAnchor};
use std::boxed::Box;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A folder of its own, removed when dropped.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let d = std::env::temp_dir().join(std::format!("pbr-tls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn openssl(dir: &Path, args: &[&str]) -> Option<()> {
    let out = Command::new("openssl").current_dir(dir).args(args).output().ok()?;
    assert!(out.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    Some(())
}

/// A root and a server certificate for www.test.pbr signed by it, with key kind `key`
/// (`genpkey` arguments), in `dir`: root.der, server.pem, server.key. `None` without OpenSSL.
fn pki(dir: &Path, key: &[&str], days: &str, root_name: &str) -> Option<Vec<u8>> {
    for name in ["root", "server"] {
        let out = std::format!("{name}.key");
        let mut args = std::vec!["genpkey"];
        args.extend(key);
        args.extend(["-out", out.as_str()]);
        openssl(dir, &args)?;
    }
    std::fs::write(dir.join("root.cnf"), "[req]\ndistinguished_name=dn\n[dn]\n[v3]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign\n").unwrap();
    let subject = std::format!("/CN={root_name}");
    openssl(
        dir,
        &[
            "req",
            "-x509",
            "-new",
            "-key",
            "root.key",
            "-out",
            "root.pem",
            "-subj",
            &subject,
            "-days",
            "30",
            "-extensions",
            "v3",
            "-config",
            "root.cnf",
        ],
    )?;
    openssl(dir, &["x509", "-in", "root.pem", "-outform", "DER", "-out", "root.der"])?;
    std::fs::write(dir.join("server.ext"), "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:www.test.pbr,IP:127.0.0.1\n").unwrap();
    openssl(
        dir,
        &["req", "-new", "-key", "server.key", "-out", "server.csr", "-subj", "/CN=www.test.pbr"],
    )?;
    openssl(
        dir,
        &[
            "x509",
            "-req",
            "-in",
            "server.csr",
            "-CA",
            "root.pem",
            "-CAkey",
            "root.key",
            "-out",
            "server.pem",
            "-days",
            days,
            "-extfile",
            "server.ext",
            "-set_serial",
            "9",
        ],
    )?;
    Some(std::fs::read(dir.join("root.der")).unwrap())
}

/// `openssl s_server` for one connection, answering HTTP with its status page; its port.
struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn server(dir: &Path, extra: &[&str]) -> Server {
    // A free port: bound, then let go for the server to take.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let accept = std::format!("127.0.0.1:{port}");
    let child = Command::new("openssl")
        .current_dir(dir)
        .args([
            "s_server",
            "-accept",
            &accept,
            "-cert",
            "server.pem",
            "-key",
            "server.key",
            "-www",
            "-quiet",
        ])
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // Until it listens (the probe is a connection it drops; it then waits for the next).
    for _ in 0..500 {
        if TcpStream::connect(&accept).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Server { child, port }
}

/// Whether this computer's OpenSSL has ML-KEM (3.5 and later).
fn openssl_has_ml_kem() -> bool {
    Command::new("openssl")
        .args(["list", "-kem-algorithms"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("ML-KEM-768"))
}

/// Seconds since 1970, now.
fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A config trusting `root` (its DER kept for the rest of the test run), at time `at`.
fn config(root: Vec<u8>, at: i64, aes_first: bool) -> Config {
    let der: &'static [u8] = Box::leak(root.into_boxed_slice());
    let anchor = TrustAnchor::from_certificate(&Certificate::parse(der).unwrap());
    let mut state = at as u64 ^ 0x9e37_79b9_7f4a_7c15;
    Config {
        verifier: Box::new(WebPki { roots: std::vec![anchor], now: at, built: 0 }),
        aes_first,
        alpn: Some(b"http/1.1"),
        random: Box::new(move |out: &mut [u8]| {
            for b in out.iter_mut() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                *b = state as u8;
            }
        }),
    }
}

/// Connects to `port` as `host`, sends a request, and answers the server's whole reply, or the
/// error the handshake ended with.
fn fetch(config: Config, port: u16, host: &str) -> Result<(Client, String), Error> {
    let mut sock = TcpStream::connect(("127.0.0.1", port)).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut c = Client::new(config, host);
    let mut buf = std::vec![0u8; 32 * 1024];
    let mut sent_request = false;
    let mut reply = Vec::new();
    loop {
        let out = c.take_outgoing();
        if !out.is_empty() {
            let _ = sock.write_all(&out);
        }
        if c.is_connected() && !sent_request {
            c.write(b"GET / HTTP/1.0\r\n\r\n")?;
            sent_request = true;
            continue;
        }
        // A read error (the server gone, or quiet for 10 seconds) ends it like the end.
        let n = sock.read(&mut buf).unwrap_or_default();
        if n == 0 {
            break;
        }
        c.receive(&buf[..n])?;
        let mut piece = [0u8; 4096];
        loop {
            let got = c.read(&mut piece);
            if got == 0 {
                break;
            }
            reply.extend_from_slice(&piece[..got]);
        }
        if c.peer_closed() {
            break;
        }
    }
    if !c.is_connected() && !c.peer_closed() {
        return Err(Error::Closed);
    }
    Ok((c, String::from_utf8_lossy(&reply).into_owned()))
}

const KEYS: &[(&str, &[&str])] = &[
    ("rsa", &["-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"]),
    ("p256", &["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256"]),
    ("p384", &["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-384"]),
    ("ed25519", &["-algorithm", "ED25519"]),
];

#[test]
fn against_openssl_every_key_suite_and_group() {
    for (kind, key) in KEYS {
        let dir = Scratch::new(kind);
        let Some(root) = pki(&dir.0, key, "10", "TLS Test Root") else {
            std::eprintln!("skipped: no openssl");
            return;
        };
        let cases: &[(&[&str], bool, &str)] = &[
            (&["-ciphersuites", "TLS_AES_128_GCM_SHA256"], true, "TLS_AES_128_GCM_SHA256"),
            (&["-ciphersuites", "TLS_AES_256_GCM_SHA384"], true, "TLS_AES_256_GCM_SHA384"),
            (
                &["-ciphersuites", "TLS_CHACHA20_POLY1305_SHA256"],
                false,
                "TLS_CHACHA20_POLY1305_SHA256",
            ),
            (&["-groups", "X25519MLKEM768"], true, "TLSv1.3"),
            (&["-groups", "X25519"], true, "TLSv1.3"),
            // P-256 alone: we sent no share for it, so the server asks again (HelloRetryRequest).
            (&["-groups", "P-256"], false, "TLSv1.3"),
        ];
        for (extra, aes_first, want) in cases {
            // OpenSSL before 3.5 (GitHub's runners have 3.0) has no ML-KEM to serve the hybrid.
            if extra.contains(&"X25519MLKEM768") && !openssl_has_ml_kem() {
                std::eprintln!("skipped X25519MLKEM768: this OpenSSL has no ML-KEM");
                continue;
            }
            let s = server(&dir.0, extra);
            let result = fetch(config(root.clone(), now(), *aes_first), s.port, "www.test.pbr");
            let (c, reply) = result.unwrap_or_else(|e| panic!("{kind} {extra:?}: {e:?}"));
            assert!(reply.starts_with("HTTP/1.0 200 ok"), "{kind} {extra:?}: {reply:.80}");
            assert!(reply.contains(want), "{kind} {extra:?}: no {want} in the reply");
            assert_eq!(c.alpn(), None, "s_server -www doesn't choose a protocol");
        }
    }
}

#[test]
fn against_openssl_refusals() {
    let dir = Scratch::new("refusals");
    let Some(root) = pki(&dir.0, KEYS[1].1, "10", "TLS Test Root") else {
        std::eprintln!("skipped: no openssl");
        return;
    };
    // A name the certificate doesn't have.
    let s = server(&dir.0, &[]);
    let r = fetch(config(root.clone(), now(), true), s.port, "mail.test.pbr");
    assert_eq!(r.err(), Some(Error::Certificate(PathError::NameMismatch)));
    // An address it does have, as the name.
    let s = server(&dir.0, &[]);
    assert!(fetch(config(root.clone(), now(), true), s.port, "127.0.0.1").is_ok());
    // A root we don't trust.
    let other = Scratch::new("other-root");
    let other_root = pki(&other.0, KEYS[1].1, "10", "Another Root").unwrap();
    let s = server(&dir.0, &[]);
    let r = fetch(config(other_root, now(), true), s.port, "www.test.pbr");
    assert_eq!(r.err(), Some(Error::Certificate(PathError::UnknownIssuer)));
    // Expired, and a clock that was never set.
    let s = server(&dir.0, &[]);
    let r = fetch(config(root.clone(), now() + 20 * 86_400, true), s.port, "www.test.pbr");
    assert_eq!(r.err(), Some(Error::Certificate(PathError::Expired)));
    // A server that only speaks TLS 1.2 refuses us (we offer nothing else).
    let s = server(&dir.0, &["-tls1_2"]);
    let e = fetch(config(root, now(), true), s.port, "www.test.pbr").err();
    assert!(matches!(e, Some(Error::PeerAlert(_) | Error::Version | Error::Closed)), "{e:?}");
}

#[test]
fn exported_keys_match_openssls() {
    let dir = Scratch::new("export");
    let Some(root) = pki(&dir.0, KEYS[1].1, "10", "TLS Test Root") else {
        std::eprintln!("skipped: no openssl");
        return;
    };
    // Both hash lengths. Without `-www`, the server prints what it exports for the label.
    for suite in ["TLS_AES_128_GCM_SHA256", "TLS_AES_256_GCM_SHA384"] {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let out = dir.0.join(suite);
        let child = Command::new("openssl")
            .current_dir(&dir.0)
            .args(["s_server", "-accept", &std::format!("127.0.0.1:{port}")])
            .args(["-cert", "server.pem", "-key", "server.key", "-ciphersuites", suite])
            .args(["-keymatexport", "EXPORTER-test", "-keymatexportlen", "32"])
            // (It ends when its input does, so it is given one that stays open.)
            .stdin(Stdio::piped())
            .stdout(std::fs::File::create(&out).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _server = Server { child, port };
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let mut sock = loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => break s,
                Err(e) if std::time::Instant::now() > until => panic!("no server: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let mut c = Client::new(config(root.clone(), now(), true), "www.test.pbr");
        assert_eq!(c.export(b"EXPORTER-test", b"", 32), None, "nothing to export yet");
        let mut buf = [0u8; 4096];
        while !c.is_connected() {
            sock.write_all(&c.take_outgoing()).unwrap();
            let n = sock.read(&mut buf).unwrap();
            c.receive(&buf[..n]).unwrap();
        }
        sock.write_all(&c.take_outgoing()).unwrap();
        let ours = c.export(b"EXPORTER-test", b"", 32).unwrap();
        let hex: String = ours.iter().map(|b| std::format!("{b:02X}")).collect();
        // The server prints once it has our Finished.
        while !std::fs::read_to_string(&out).unwrap().contains(&hex) {
            let printed = std::fs::read_to_string(&out).unwrap();
            assert!(std::time::Instant::now() < until, "{suite}: no {hex} in: {printed}");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Another label, and another context, give something else.
        assert_ne!(ours, c.export(b"EXPORTER-tesu", b"", 32).unwrap());
        assert_ne!(ours, c.export(b"EXPORTER-test", b"x", 32).unwrap());
    }
}
