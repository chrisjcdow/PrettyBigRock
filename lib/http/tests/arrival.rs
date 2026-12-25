// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! The answer doesn't depend on how the bytes arrive, above all around the head's limit
//! and after interim answers, which the fuzzer seldom reaches.

use pbr_http::{Error, Head, Response};

fn read(data: &[u8], cuts: &[usize]) -> (Option<Head>, Vec<u8>, Result<(), Error>) {
    let (mut r, mut body, mut at) = (Response::new(false), Vec::new(), 0);
    for c in cuts.iter().copied().chain([data.len()]) {
        let piece = &data[at..c];
        at = c;
        if let Err(e) = r.receive(piece, &mut |b| body.extend_from_slice(b)) {
            return (r.head().cloned(), body, Err(e));
        }
    }
    let end = if r.done() { Ok(()) } else { r.end() };
    (r.head().cloned(), body, end)
}

#[test]
fn heads_read_the_same_however_they_arrive() {
    let mut s = 88172645463325252u64;
    let mut r = |n: usize| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as usize % n
    };
    let bits: [&[u8]; 14] = [
        b"\r\n",
        b"\n",
        b"\r",
        b"\r\n\r\n",
        b" x",
        b"A: b\r\n",
        b"HTTP/1.1 200 OK\r\n",
        b"HTTP/1.1 103 E\r\n\r\n",
        b"\xe9",
        b"Content-Length: 3\r\n",
        b"\t",
        b"\r\n\r\nabc",
        b"Transfer-Encoding: chunked\r\n",
        b"3\r\nabc\r\n0\r\n\r\n",
    ];
    let mut kinds = std::collections::BTreeMap::new();
    for i in 0..2_000 {
        let mut data = Vec::new();
        for _ in 0..r(3) {
            data.extend_from_slice(b"HTTP/1.1 103 Early\r\n");
            if i % 8 == 0 {
                data.extend_from_slice(b"X: ");
                data.resize(data.len() + r(30_000), b'x');
                data.extend_from_slice(b"\r\n");
            }
            data.extend_from_slice(b"\r\n");
        }
        data.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
        if i % 4 == 0 {
            data.extend_from_slice(b"Y: ");
            let near = (65_536usize + 12).saturating_sub(data.len() + r(24));
            data.resize(data.len() + near, b'y');
        }
        for _ in 0..r(8) {
            // (A lone newline would end nearly all of them early.)
            let k = r(bits.len());
            data.extend_from_slice(bits[if k == 1 && r(3) > 0 { 0 } else { k }]);
        }
        let whole = read(&data, &[]);
        *kinds.entry(format!("{:?}", whole.2)).or_insert(0) += 1;
        for _ in 0..3 {
            let tail = data.len().saturating_sub(60);
            let mut cuts: Vec<usize> =
                (0..r(12))
                    .map(|j| {
                        if j % 2 == 0 { tail + r(data.len() - tail + 1) } else { r(data.len() + 1) }
                    })
                    .collect();
            cuts.sort();
            assert_eq!(read(&data, &cuts), whole, "{i} {cuts:?}");
        }
        if data.len() < 300 {
            assert_eq!(read(&data, &(0..data.len()).collect::<Vec<_>>()), whole, "{i} each byte");
        }
    }
    println!("{kinds:?}");
}
