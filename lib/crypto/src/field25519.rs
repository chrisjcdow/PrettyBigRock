// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Christopher Cameron-Dow

//! Numbers modulo p = 2^255 - 19, for Ed25519 and X25519, on fiat-crypto's proven arithmetic
//! (`fiat::curve25519`; note 0039, Changes, 18 December 2026).
//!
//! fiat-crypto keeps a number as five 51-bit pieces ("limbs", least significant first), so that
//! products fit in 128 bits, and has two forms of it: *tight*, every limb carried down to about
//! 51 bits, and *loose*, after an addition or subtraction, with limbs a little larger. Its
//! multiplication takes loose numbers and gives a tight one; its addition takes tight ones and
//! gives a loose one. [`Fe`] is always tight, and each operation here does the one conversion
//! needed, so the code above reads as ordinary arithmetic. Every operation takes the same time
//! whatever the numbers are (fiat-crypto's proof covers that its code has no branches or memory
//! look-ups on them), and the few added here (choosing, comparing) use masks, never branches.

use crate::fiat::curve25519 as f;
use crate::hide::hidden;
use f::{fiat_25519_loose_field_element as Loose, fiat_25519_tight_field_element as Tight};

/// A number modulo p, in fiat-crypto's tight form.
#[derive(Clone, Copy)]
pub(crate) struct Fe(Tight);

impl Fe {
    pub(crate) const ZERO: Fe = Fe(Tight([0; 5]));
    pub(crate) const ONE: Fe = Fe(Tight([1, 0, 0, 0, 0]));

    /// A number from its five 51-bit limbs (least significant first), each below 2^51: for
    /// constants.
    pub(crate) const fn from_limbs(l: [u64; 5]) -> Fe {
        Fe(Tight(l))
    }

    /// From 32 little-endian bytes, ignoring the top bit (which the encodings of Ed25519 and
    /// X25519 both use for something else, or leave out). Also says whether the number was
    /// below p, its one canonical encoding.
    pub(crate) fn from_bytes(b: &[u8; 32]) -> (Fe, bool) {
        let mut top_cleared = *b;
        top_cleared[31] &= 0x7f;
        let mut t = Tight([0; 5]);
        f::fiat_25519_from_bytes(&mut t, &top_cleared);
        let fe = Fe(t);
        let canonical = crate::poly1305::equal(&fe.to_bytes(), &top_cleared);
        (fe, canonical)
    }

    /// The canonical 32 bytes: fully reduced below p.
    pub(crate) fn to_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        f::fiat_25519_to_bytes(&mut out, &self.0);
        out
    }

    fn relax(self) -> Loose {
        let mut l = Loose([0; 5]);
        f::fiat_25519_relax(&mut l, &self.0);
        l
    }

    fn carry(l: &Loose) -> Fe {
        let mut t = Tight([0; 5]);
        f::fiat_25519_carry(&mut t, l);
        Fe(t)
    }

    pub(crate) fn add(self, o: Fe) -> Fe {
        let mut l = Loose([0; 5]);
        f::fiat_25519_add(&mut l, &self.0, &o.0);
        Fe::carry(&l)
    }

    pub(crate) fn sub(self, o: Fe) -> Fe {
        let mut l = Loose([0; 5]);
        f::fiat_25519_sub(&mut l, &self.0, &o.0);
        Fe::carry(&l)
    }

    pub(crate) fn neg(self) -> Fe {
        let mut l = Loose([0; 5]);
        f::fiat_25519_opp(&mut l, &self.0);
        Fe::carry(&l)
    }

    pub(crate) fn mul(self, o: Fe) -> Fe {
        let mut t = Tight([0; 5]);
        f::fiat_25519_carry_mul(&mut t, &self.relax(), &o.relax());
        Fe(t)
    }

    pub(crate) fn square(self) -> Fe {
        let mut t = Tight([0; 5]);
        f::fiat_25519_carry_square(&mut t, &self.relax());
        Fe(t)
    }

    /// self × 121666, X25519's constant (a24 + 1, RFC 7748 section 5).
    pub(crate) fn mul_121666(self) -> Fe {
        let mut t = Tight([0; 5]);
        f::fiat_25519_carry_scmul_121666(&mut t, &self.relax());
        Fe(t)
    }

    /// self^(2^k).
    fn pow2k(self, k: u32) -> Fe {
        let mut r = self;
        for _ in 0..k {
            r = r.square();
        }
        r
    }

    /// (self^(2^250 - 1), self^11): the shared start of inversion and square roots, the
    /// standard addition chain.
    fn pow22501(self) -> (Fe, Fe) {
        let t0 = self.square(); // 2
        let t1 = t0.square().square(); // 8
        let t1 = self.mul(t1); // 9
        let t0 = t0.mul(t1); // 11
        let t2 = t0.square(); // 22
        let t1 = t1.mul(t2); // 31 = 2^5 - 1
        let t2 = t1.pow2k(5).mul(t1); // 2^10 - 1
        let t3 = t2.pow2k(10).mul(t2); // 2^20 - 1
        let t3 = t3.pow2k(20).mul(t3); // 2^40 - 1
        let t3 = t3.pow2k(10).mul(t2); // 2^50 - 1
        let t4 = t3.pow2k(50).mul(t3); // 2^100 - 1
        let t4 = t4.pow2k(100).mul(t4); // 2^200 - 1
        let t4 = t4.pow2k(50).mul(t3); // 2^250 - 1
        (t4, t0)
    }

    /// 1/self, as self^(p-2) (0 for 0).
    pub(crate) fn invert(self) -> Fe {
        let (t, eleven) = self.pow22501();
        t.pow2k(5).mul(eleven) // 2^255 - 21 = p - 2
    }

    /// self^((p-5)/8), used to take square roots.
    pub(crate) fn pow_p58(self) -> Fe {
        let (t, _) = self.pow22501();
        t.pow2k(2).mul(self) // 2^252 - 3 = (p - 5) / 8
    }

    pub(crate) fn is_zero(self) -> bool {
        self.to_bytes().iter().fold(0u8, |a, b| a | b) == 0
    }

    /// The low bit of the canonical value: RFC 8032's "negative".
    pub(crate) fn is_negative(self) -> bool {
        self.to_bytes()[0] & 1 == 1
    }

    pub(crate) fn equals(self, o: Fe) -> bool {
        crate::poly1305::equal(&self.to_bytes(), &o.to_bytes())
    }

    /// `b` if `choose`, else `a`, with no branch.
    pub(crate) fn select(a: Fe, b: Fe, choose: bool) -> Fe {
        let mut out = [0u64; 5];
        f::fiat_25519_selectznz(&mut out, hidden(u64::from(choose)) as u8, &a.0.0, &b.0.0);
        Fe(Tight(out))
    }

    /// Swaps `a` and `b` if `swap`, with no branch (X25519's ladder, RFC 7748 section 5).
    pub(crate) fn swap(a: &mut Fe, b: &mut Fe, swap: bool) {
        let (x, y) = (Fe::select(*a, *b, swap), Fe::select(*b, *a, swap));
        (*a, *b) = (x, y);
    }
}
