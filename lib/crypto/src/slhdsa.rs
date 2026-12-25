// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! SLH-DSA-SHAKE-256s signatures, from FIPS 205 ("Stateless Hash-Based Digital Signature
//! Standard"), the parameter set at its highest security level (category 5, 256 bits).
//!
//! SLH-DSA's security rests on nothing but its hash function (SHAKE256 here): no number theory a
//! quantum computer could undo, which is why PrettyBigRock's releases are signed with it as
//! well as Ed25519 (`docs/m8-plan.md`, Q14). Its price is size and time: a signature is 29,792
//! bytes, and signing takes seconds; checking is quick.
//!
//! It is built in layers, each FIPS 205 algorithm a function here with the same name:
//! - **WOTS+** (section 5): a one-time signature. Each of 67 hash chains is walked a number of
//!   steps set by a 4-bit piece of the message; the signature is where each chain was stopped,
//!   and checking walks each the rest of the way to the public key.
//! - **XMSS** (section 6): 256 WOTS+ keys under a Merkle tree of height 8, so each can sign once.
//! - **The hypertree** (section 7): 8 layers of XMSS trees, each signing the root of one below:
//!   2^64 WOTS+ keys at the bottom in all, so the chance of one being picked twice is negligible.
//! - **FORS** (section 8): a few-time signature of the message itself, by 22 trees of height 14;
//!   the hypertree signs its public key.
//!
//! Every hash is SHAKE256 over a public seed, an *address* saying where in this structure it is
//! (so no two hashes anywhere are of the same input), and the data. Secret values are only ever
//! hashed, never branched on, so timing gives nothing away.

use crate::sha3::Shake256;
use crate::wipe::{Secret, clearing_stack, wipe};
use alloc::vec;
use alloc::vec::Vec;

/// The hash length: 32 bytes.
const N: usize = 32;
/// The hypertree's height (64) and layers (8): each XMSS tree is 8 high.
const H: usize = 64;
const D: usize = 8;
const HP: usize = H / D;
/// FORS: 22 trees of height 14.
const A: usize = 14;
const K: usize = 22;
/// WOTS+: 4 bits a chain step (w = 16), 64 + 3 chains.
const LG_W: usize = 4;
const W: usize = 16;
const LEN1: usize = 64;
const LEN2: usize = 3;
const LEN: usize = LEN1 + LEN2;
/// The message digest's length: FORS's 22 x 14 bits, then the tree index, then the leaf index.
const M: usize = 47;

/// A public key: PK.seed and PK.root.
pub const PUBLIC_KEY_BYTES: usize = 2 * N;
/// A private key: SK.seed, SK.prf, then the public key.
pub const SECRET_KEY_BYTES: usize = 4 * N;
/// A signature: R, the FORS signature (22 x (1 + 14) hashes), the hypertree signature
/// (8 x (67 + 8) hashes).
pub const SIGNATURE_BYTES: usize = N + K * (1 + A) * N + D * (LEN + HP) * N;

// ---- Addresses (FIPS 205, section 4.2) ------------------------------------------------------

const WOTS_HASH: u32 = 0;
const WOTS_PK: u32 = 1;
const TREE: u32 = 2;
const FORS_TREE: u32 = 3;
const FORS_ROOTS: u32 = 4;
const WOTS_PRF: u32 = 5;
const FORS_PRF: u32 = 6;

/// The 32-byte address: layer (bytes 0-3), tree (4-15), type (16-19), then three words whose
/// meaning depends on the type (key pair, chain or tree height, hash or tree index).
#[derive(Clone, Copy)]
struct Adrs([u8; 32]);

impl Adrs {
    fn new() -> Adrs {
        Adrs([0; 32])
    }
    fn word(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }
    fn get(&self, at: usize) -> u32 {
        u32::from_be_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }
    fn set_layer(&mut self, l: u32) {
        self.word(0, l);
    }
    fn set_tree(&mut self, t: u64) {
        self.0[4..8].fill(0);
        self.0[8..16].copy_from_slice(&t.to_be_bytes());
    }
    /// Sets the type and clears the three words after it.
    fn set_type(&mut self, t: u32) {
        self.word(16, t);
        self.0[20..32].fill(0);
    }
    fn set_keypair(&mut self, k: u32) {
        self.word(20, k);
    }
    fn keypair(&self) -> u32 {
        self.get(20)
    }
    fn set_chain(&mut self, c: u32) {
        self.word(24, c);
    }
    fn set_hash(&mut self, h: u32) {
        self.word(28, h);
    }
    fn set_tree_height(&mut self, z: u32) {
        self.word(24, z);
    }
    fn set_tree_index(&mut self, i: u32) {
        self.word(28, i);
    }
    fn tree_index(&self) -> u32 {
        self.get(28)
    }
}

// ---- The hash functions for SHAKE (section 11.1) --------------------------------------------

/// SHAKE256 of the pieces, `N` bytes out.
fn shake(pieces: &[&[u8]]) -> [u8; N] {
    let mut s = Shake256::new();
    for p in pieces {
        s.update(p);
    }
    let mut out = [0u8; N];
    s.squeeze(&mut out);
    out
}

/// F, H and T_l are all the same for SHAKE: SHAKE256(PK.seed || ADRS || data).
fn t(pk_seed: &[u8; N], adrs: &Adrs, data: &[u8]) -> [u8; N] {
    shake(&[pk_seed, &adrs.0, data])
}

/// PRF(PK.seed, SK.seed, ADRS): the secret values, made from the private seed.
fn prf(pk_seed: &[u8; N], sk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    shake(&[pk_seed, &adrs.0, sk_seed])
}

// ---- Helpers (section 4.4) ------------------------------------------------------------------

/// The big-endian number in `x` (at most 8 bytes).
fn to_int(x: &[u8]) -> u64 {
    x.iter().fold(0u64, |a, &b| a << 8 | u64::from(b))
}

/// `x` as `out.len()` pieces of `b` bits each, most significant first (base_2b).
fn base_2b(x: &[u8], b: usize, out: &mut [u32]) {
    let (mut at, mut bits, mut total) = (0usize, 0usize, 0u64);
    for o in out.iter_mut() {
        while bits < b {
            total = total << 8 | u64::from(x[at]);
            at += 1;
            bits += 8;
        }
        bits -= b;
        *o = ((total >> bits) & ((1 << b) - 1)) as u32;
    }
}

// ---- WOTS+ (section 5) ----------------------------------------------------------------------

/// Walks `s` steps along a chain from `x`, starting at step `i` (algorithm 5, chain).
fn chain(x: &[u8; N], i: u32, s: u32, pk_seed: &[u8; N], adrs: &mut Adrs) -> [u8; N] {
    let mut tmp = *x;
    for j in i..i + s {
        adrs.set_hash(j);
        tmp = t(pk_seed, adrs, &tmp);
    }
    tmp
}

/// The message's 4-bit pieces with their checksum appended: how far along each chain to go.
fn wots_digits(m: &[u8; N]) -> [u32; LEN] {
    let mut msg = [0u32; LEN];
    base_2b(m, LG_W, &mut msg[..LEN1]);
    let csum: u32 = msg[..LEN1].iter().map(|&d| (W as u32 - 1) - d).sum();
    // The checksum, shifted so its bits fill whole base-w digits (algorithm 7, line 8).
    let shifted = csum << ((8 - (LEN2 * LG_W) % 8) % 8);
    let bytes = shifted.to_be_bytes();
    let take = (LEN2 * LG_W).div_ceil(8);
    base_2b(&bytes[4 - take..], LG_W, &mut msg[LEN1..]);
    msg
}

/// A WOTS+ public key (algorithm 6, wots_pkGen).
fn wots_pk_gen(sk_seed: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let mut sk_adrs = *adrs;
    sk_adrs.set_type(WOTS_PRF);
    sk_adrs.set_keypair(adrs.keypair());
    let mut adrs = *adrs;
    let mut tops = vec![0u8; LEN * N];
    for i in 0..LEN {
        sk_adrs.set_chain(i as u32);
        let mut sk = prf(pk_seed, sk_seed, &sk_adrs);
        adrs.set_chain(i as u32);
        tops[i * N..(i + 1) * N].copy_from_slice(&chain(&sk, 0, W as u32 - 1, pk_seed, &mut adrs));
        wipe(&mut sk);
    }
    let mut pk_adrs = adrs;
    pk_adrs.set_type(WOTS_PK);
    pk_adrs.set_keypair(adrs.keypair());
    t(pk_seed, &pk_adrs, &tops)
}

/// A WOTS+ signature of `m` (algorithm 7, wots_sign).
fn wots_sign(m: &[u8; N], sk_seed: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs) -> Vec<u8> {
    let msg = wots_digits(m);
    let mut sk_adrs = *adrs;
    sk_adrs.set_type(WOTS_PRF);
    sk_adrs.set_keypair(adrs.keypair());
    let mut adrs = *adrs;
    let mut sig = vec![0u8; LEN * N];
    for i in 0..LEN {
        sk_adrs.set_chain(i as u32);
        let mut sk = prf(pk_seed, sk_seed, &sk_adrs);
        adrs.set_chain(i as u32);
        sig[i * N..(i + 1) * N].copy_from_slice(&chain(&sk, 0, msg[i], pk_seed, &mut adrs));
        wipe(&mut sk);
    }
    sig
}

/// The WOTS+ public key a signature of `m` leads to (algorithm 8, wots_pkFromSig).
fn wots_pk_from_sig(sig: &[u8], m: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let msg = wots_digits(m);
    let mut adrs = *adrs;
    let mut tops = vec![0u8; LEN * N];
    for i in 0..LEN {
        adrs.set_chain(i as u32);
        let x: [u8; N] = sig[i * N..(i + 1) * N].try_into().unwrap_or([0; N]);
        let top = chain(&x, msg[i], W as u32 - 1 - msg[i], pk_seed, &mut adrs);
        tops[i * N..(i + 1) * N].copy_from_slice(&top);
    }
    let mut pk_adrs = adrs;
    pk_adrs.set_type(WOTS_PK);
    pk_adrs.set_keypair(adrs.keypair());
    t(pk_seed, &pk_adrs, &tops)
}

// ---- XMSS (section 6) -----------------------------------------------------------------------

/// The root of the subtree of height `z` whose leftmost leaf is `i * 2^z` (algorithm 9,
/// xmss_node).
fn xmss_node(sk_seed: &[u8; N], i: u32, z: u32, pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let mut adrs = *adrs;
    if z == 0 {
        adrs.set_type(WOTS_HASH);
        adrs.set_keypair(i);
        return wots_pk_gen(sk_seed, pk_seed, &adrs);
    }
    let l = xmss_node(sk_seed, 2 * i, z - 1, pk_seed, &adrs);
    let r = xmss_node(sk_seed, 2 * i + 1, z - 1, pk_seed, &adrs);
    adrs.set_type(TREE);
    adrs.set_tree_height(z);
    adrs.set_tree_index(i);
    t(pk_seed, &adrs, &[l, r].concat())
}

/// An XMSS signature: the WOTS+ signature by leaf `idx`, and its authentication path (the
/// sibling at each height) (algorithm 10, xmss_sign).
fn xmss_sign(m: &[u8; N], sk_seed: &[u8; N], idx: u32, pk_seed: &[u8; N], adrs: &Adrs) -> Vec<u8> {
    let mut auth = Vec::with_capacity(HP * N);
    for j in 0..HP as u32 {
        let k = (idx >> j) ^ 1;
        auth.extend_from_slice(&xmss_node(sk_seed, k, j, pk_seed, adrs));
    }
    let mut adrs = *adrs;
    adrs.set_type(WOTS_HASH);
    adrs.set_keypair(idx);
    let mut sig = wots_sign(m, sk_seed, pk_seed, &adrs);
    sig.extend_from_slice(&auth);
    sig
}

/// The root an XMSS signature of `m` by leaf `idx` leads to (algorithm 11, xmss_pkFromSig).
fn xmss_pk_from_sig(idx: u32, sig: &[u8], m: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let mut adrs = *adrs;
    adrs.set_type(WOTS_HASH);
    adrs.set_keypair(idx);
    let (wots, auth) = sig.split_at(LEN * N);
    let mut node = wots_pk_from_sig(wots, m, pk_seed, &adrs);
    adrs.set_type(TREE);
    adrs.set_tree_index(idx);
    for k in 0..HP {
        adrs.set_tree_height(k as u32 + 1);
        let sibling = &auth[k * N..(k + 1) * N];
        if (idx >> k) & 1 == 0 {
            adrs.set_tree_index(adrs.tree_index() / 2);
            node = t(pk_seed, &adrs, &[&node[..], sibling].concat());
        } else {
            adrs.set_tree_index((adrs.tree_index() - 1) / 2);
            node = t(pk_seed, &adrs, &[sibling, &node[..]].concat());
        }
    }
    node
}

// ---- The hypertree (section 7) --------------------------------------------------------------

/// A hypertree signature of `m`, from the leaf `idx_leaf` of tree `idx_tree` at the bottom
/// (algorithm 12, ht_sign).
fn ht_sign(
    m: &[u8; N],
    sk_seed: &[u8; N],
    pk_seed: &[u8; N],
    mut idx_tree: u64,
    mut idx_leaf: u32,
) -> Vec<u8> {
    let mut adrs = Adrs::new();
    adrs.set_tree(idx_tree);
    let mut sig = xmss_sign(m, sk_seed, idx_leaf, pk_seed, &adrs);
    let mut root = xmss_pk_from_sig(idx_leaf, &sig, m, pk_seed, &adrs);
    for j in 1..D {
        idx_leaf = (idx_tree & ((1 << HP) - 1)) as u32;
        idx_tree >>= HP;
        adrs.set_layer(j as u32);
        adrs.set_tree(idx_tree);
        let s = xmss_sign(&root, sk_seed, idx_leaf, pk_seed, &adrs);
        if j < D - 1 {
            root = xmss_pk_from_sig(idx_leaf, &s, &root, pk_seed, &adrs);
        }
        sig.extend_from_slice(&s);
    }
    sig
}

/// Whether a hypertree signature of `m` leads to `pk_root` (algorithm 13, ht_verify).
fn ht_verify(
    m: &[u8; N],
    sig: &[u8],
    pk_seed: &[u8; N],
    mut idx_tree: u64,
    mut idx_leaf: u32,
    pk_root: &[u8; N],
) -> bool {
    let each = (LEN + HP) * N;
    let mut adrs = Adrs::new();
    adrs.set_tree(idx_tree);
    let mut node = xmss_pk_from_sig(idx_leaf, &sig[..each], m, pk_seed, &adrs);
    for j in 1..D {
        idx_leaf = (idx_tree & ((1 << HP) - 1)) as u32;
        idx_tree >>= HP;
        adrs.set_layer(j as u32);
        adrs.set_tree(idx_tree);
        node = xmss_pk_from_sig(idx_leaf, &sig[j * each..(j + 1) * each], &node, pk_seed, &adrs);
    }
    crate::poly1305::equal(&node, pk_root)
}

// ---- FORS (section 8) -----------------------------------------------------------------------

/// FORS's secret value number `idx` (algorithm 14, fors_skGen).
fn fors_sk_gen(sk_seed: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs, idx: u32) -> [u8; N] {
    let mut sk_adrs = *adrs;
    sk_adrs.set_type(FORS_PRF);
    sk_adrs.set_keypair(adrs.keypair());
    sk_adrs.set_tree_index(idx);
    prf(pk_seed, sk_seed, &sk_adrs)
}

/// The root of the FORS subtree of height `z` at index `i` (algorithm 15, fors_node).
fn fors_node(sk_seed: &[u8; N], i: u32, z: u32, pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let mut adrs = *adrs;
    if z == 0 {
        let mut sk = fors_sk_gen(sk_seed, pk_seed, &adrs, i);
        adrs.set_tree_height(0);
        adrs.set_tree_index(i);
        let node = t(pk_seed, &adrs, &sk);
        wipe(&mut sk);
        return node;
    }
    let l = fors_node(sk_seed, 2 * i, z - 1, pk_seed, &adrs);
    let r = fors_node(sk_seed, 2 * i + 1, z - 1, pk_seed, &adrs);
    adrs.set_tree_height(z);
    adrs.set_tree_index(i);
    t(pk_seed, &adrs, &[l, r].concat())
}

/// A FORS signature of the message digest `md` (algorithm 16, fors_sign).
fn fors_sign(md: &[u8], sk_seed: &[u8; N], pk_seed: &[u8; N], adrs: &Adrs) -> Vec<u8> {
    let mut indices = [0u32; K];
    base_2b(md, A, &mut indices);
    let mut sig = Vec::with_capacity(K * (A + 1) * N);
    for (i, &index) in indices.iter().enumerate() {
        let base = (i as u32) << A;
        sig.extend_from_slice(&fors_sk_gen(sk_seed, pk_seed, adrs, base + index));
        for j in 0..A as u32 {
            let s = (index >> j) ^ 1;
            sig.extend_from_slice(&fors_node(
                sk_seed,
                (i as u32) << (A as u32 - j) | s,
                j,
                pk_seed,
                adrs,
            ));
        }
    }
    sig
}

/// The FORS public key a signature of `md` leads to (algorithm 17, fors_pkFromSig).
fn fors_pk_from_sig(sig: &[u8], md: &[u8], pk_seed: &[u8; N], adrs: &Adrs) -> [u8; N] {
    let mut indices = [0u32; K];
    base_2b(md, A, &mut indices);
    let mut adrs = *adrs;
    let mut roots = vec![0u8; K * N];
    for (i, &index) in indices.iter().enumerate() {
        let part = &sig[i * (A + 1) * N..(i + 1) * (A + 1) * N];
        adrs.set_tree_height(0);
        adrs.set_tree_index(((i as u32) << A) + index);
        let mut node = t(pk_seed, &adrs, &part[..N]);
        for j in 0..A {
            let sibling = &part[(j + 1) * N..(j + 2) * N];
            adrs.set_tree_height(j as u32 + 1);
            if (index >> j) & 1 == 0 {
                adrs.set_tree_index(adrs.tree_index() / 2);
                node = t(pk_seed, &adrs, &[&node[..], sibling].concat());
            } else {
                adrs.set_tree_index((adrs.tree_index() - 1) / 2);
                node = t(pk_seed, &adrs, &[sibling, &node[..]].concat());
            }
        }
        roots[i * N..(i + 1) * N].copy_from_slice(&node);
    }
    let mut pk_adrs = adrs;
    pk_adrs.set_type(FORS_ROOTS);
    pk_adrs.set_keypair(adrs.keypair());
    t(pk_seed, &pk_adrs, &roots)
}

// ---- SLH-DSA (sections 9 and 10) ------------------------------------------------------------

/// Splits the message digest into FORS's part, the tree index and the leaf index (algorithm 19,
/// lines 7 to 10).
fn split_digest(digest: &[u8; M]) -> (&[u8], u64, u32) {
    let md = &digest[..(K * A).div_ceil(8)];
    let tree_bytes = (H - H / D).div_ceil(8);
    let leaf_bytes = (H / D).div_ceil(8);
    let start = (K * A).div_ceil(8);
    let idx_tree = to_int(&digest[start..start + tree_bytes]) & ((1u64 << (H - H / D)) - 1);
    let idx_leaf = (to_int(&digest[start + tree_bytes..start + tree_bytes + leaf_bytes])
        & ((1 << (H / D)) - 1)) as u32;
    (md, idx_tree, idx_leaf)
}

/// H_msg: the message digest (section 11.1).
fn h_msg(r: &[u8; N], pk_seed: &[u8; N], pk_root: &[u8; N], m: &[&[u8]]) -> [u8; M] {
    let mut s = Shake256::new();
    s.update(r);
    s.update(pk_seed);
    s.update(pk_root);
    for p in m {
        s.update(p);
    }
    let mut out = [0u8; M];
    s.squeeze(&mut out);
    out
}

/// A private key: SK.seed, SK.prf, PK.seed and PK.root, wiped when dropped. It can't be
/// printed.
pub struct SecretKey {
    bytes: Secret,
}

/// Part `i` of a key's bytes, where it is (not a copy, which would have to be wiped).
fn part(bytes: &[u8], i: usize) -> &[u8; N] {
    bytes[i * N..].first_chunk().expect("a key has four parts")
}

impl SecretKey {
    /// The key made from three secret random values (algorithm 18, slh_keygen_internal): this
    /// builds the top XMSS tree to find PK.root, so it takes a moment.
    pub fn from_seeds(sk_seed: &[u8; N], sk_prf: &[u8; N], pk_seed: &[u8; N]) -> SecretKey {
        clearing_stack::<{ 32 * 1024 }, _>(|| SecretKey::make(sk_seed, sk_prf, pk_seed))
    }

    fn make(sk_seed: &[u8; N], sk_prf: &[u8; N], pk_seed: &[u8; N]) -> SecretKey {
        let mut adrs = Adrs::new();
        adrs.set_layer(D as u32 - 1);
        let root = xmss_node(sk_seed, 0, HP as u32, pk_seed, &adrs);
        let mut bytes = Secret::zeros(SECRET_KEY_BYTES);
        bytes[..N].copy_from_slice(sk_seed);
        bytes[N..2 * N].copy_from_slice(sk_prf);
        bytes[2 * N..3 * N].copy_from_slice(pk_seed);
        bytes[3 * N..].copy_from_slice(&root);
        SecretKey { bytes }
    }

    /// A key from its 128 stored bytes, if PK.root is right for SK.seed and PK.seed. (Damage to
    /// SK.prf can't be seen from this: it only chooses the signatures' random-looking part, and
    /// any value of it makes good ones. The file a key is kept in must notice damage itself.)
    pub fn from_bytes(bytes: &[u8; SECRET_KEY_BYTES]) -> Option<SecretKey> {
        let key = SecretKey::from_seeds(part(bytes, 0), part(bytes, 1), part(bytes, 2));
        crate::poly1305::equal(&key.bytes, bytes).then_some(key)
    }

    /// The 128 bytes to keep (locked, note 0042): handle with care.
    pub fn to_bytes(&self) -> &[u8; SECRET_KEY_BYTES] {
        self.bytes.first_chunk().expect("made this long")
    }

    /// The public key: PK.seed and PK.root.
    pub fn public(&self) -> [u8; PUBLIC_KEY_BYTES] {
        let mut pk = [0u8; PUBLIC_KEY_BYTES];
        pk.copy_from_slice(&self.bytes[2 * N..]);
        pk
    }

    /// The signature of `message`, in FIPS 205's "pure" form with the given `context` (at most
    /// 255 bytes; usually empty), and deterministic: the same key and message always give the
    /// same signature (algorithm 22, slh_sign, with addrnd = PK.seed). Takes seconds.
    pub fn sign(&self, message: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        clearing_stack::<{ 32 * 1024 }, _>(|| self.sign_with(message, context))
    }

    fn sign_with(&self, message: &[u8], context: &[u8]) -> Option<Vec<u8>> {
        let prefix = context_prefix(context)?;
        let part = |i| part(&self.bytes, i);
        let (sk_seed, sk_prf, pk_seed, pk_root) = (part(0), part(1), part(2), part(3));
        let m: [&[u8]; 3] = [&prefix[..2], context, message];
        // R = PRF_msg(SK.prf, opt_rand, M), opt_rand being PK.seed for the deterministic form.
        let mut s = Shake256::new();
        s.update(sk_prf);
        s.update(pk_seed);
        for p in m {
            s.update(p);
        }
        let mut r = [0u8; N];
        s.squeeze(&mut r);
        let digest = h_msg(&r, pk_seed, pk_root, &m);
        let (md, idx_tree, idx_leaf) = split_digest(&digest);
        let mut adrs = Adrs::new();
        adrs.set_tree(idx_tree);
        adrs.set_type(FORS_TREE);
        adrs.set_keypair(idx_leaf);
        let fors = fors_sign(md, sk_seed, pk_seed, &adrs);
        let pk_fors = fors_pk_from_sig(&fors, md, pk_seed, &adrs);
        let ht = ht_sign(&pk_fors, sk_seed, pk_seed, idx_tree, idx_leaf);
        let mut sig = Vec::with_capacity(SIGNATURE_BYTES);
        sig.extend_from_slice(&r);
        sig.extend_from_slice(&fors);
        sig.extend_from_slice(&ht);
        Some(sig)
    }
}

/// The two bytes FIPS 205's pure form puts before the context: 0 (pure), then its length.
fn context_prefix(context: &[u8]) -> Option<[u8; 2]> {
    Some([0, u8::try_from(context.len()).ok()?])
}

/// Whether `signature` is `public`'s signature of `message` with `context`, in the pure form
/// (algorithm 24, slh_verify).
pub fn verify(
    public: &[u8; PUBLIC_KEY_BYTES],
    message: &[u8],
    context: &[u8],
    signature: &[u8],
) -> bool {
    let Some(prefix) = context_prefix(context) else { return false };
    if signature.len() != SIGNATURE_BYTES {
        return false;
    }
    let pk_seed: [u8; N] = public[..N].try_into().unwrap_or([0; N]);
    let pk_root: [u8; N] = public[N..].try_into().unwrap_or([0; N]);
    let r: [u8; N] = signature[..N].try_into().unwrap_or([0; N]);
    let fors_len = K * (A + 1) * N;
    let fors = &signature[N..N + fors_len];
    let ht = &signature[N + fors_len..];
    let m: [&[u8]; 3] = [&prefix[..2], context, message];
    let digest = h_msg(&r, &pk_seed, &pk_root, &m);
    let (md, idx_tree, idx_leaf) = split_digest(&digest);
    let mut adrs = Adrs::new();
    adrs.set_tree(idx_tree);
    adrs.set_type(FORS_TREE);
    adrs.set_keypair(idx_leaf);
    let pk_fors = fors_pk_from_sig(fors, md, &pk_seed, &adrs);
    ht_verify(&pk_fors, ht, &pk_seed, idx_tree, idx_leaf, &pk_root)
}
