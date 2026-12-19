//! Tiny std-only encoders: base64 (RFC 4648) and PNG (RGB8) with a fixed-Huffman DEFLATE.

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard-alphabet base64 with `=` padding.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for k in 0..4 {
            if k <= c.len() {
                out.push(B64[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC_TABLE: [u32; 256] = crc_table();

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut c = !0u32;
    for b in parts.iter().copied().flatten() {
        c = CRC_TABLE[((c ^ u32::from(*b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// LSB-first bit writer.
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, bits: u32) {
        self.acc |= u64::from(v) << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    /// Huffman codes are packed MSB-first.
    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }
    fn lit(&mut self, v: u32) {
        match v {
            0..=143 => self.code(0x30 + v, 8),
            144..=255 => self.code(0x190 + v - 144, 9),
            256..=279 => self.code(v - 256, 7),
            _ => self.code(0xC0 + v - 280, 8),
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const WINDOW: usize = 32768;
const MAX_CHAIN: usize = 32;
const HASH_BITS: u32 = 15;

fn hash3(d: &[u8], i: usize) -> usize {
    let v = (u32::from(d[i]) << 16) | (u32::from(d[i + 1]) << 8) | u32::from(d[i + 2]);
    (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

/// Raw DEFLATE stream: one final fixed-Huffman block, greedy LZ77 with hash chains.
fn deflate(d: &[u8]) -> Vec<u8> {
    let n = d.len();
    let mut w = Bits {
        out: Vec::with_capacity(n / 4 + 16),
        acc: 0,
        n: 0,
    };
    w.put(1, 1); // BFINAL
    w.put(1, 2); // BTYPE = fixed Huffman
    let mut head = vec![0u32; 1 << HASH_BITS]; // position + 1, 0 = empty
    let mut prev = vec![0u32; WINDOW];
    let insert = |head: &mut [u32], prev: &mut [u32], i: usize| {
        if i + 3 <= n {
            let h = hash3(d, i);
            prev[i % WINDOW] = head[h];
            head[h] = i as u32 + 1;
        }
    };
    let mut i = 0;
    while i < n {
        let (mut best_len, mut best_dist) = (0usize, 0usize);
        if i + 3 <= n {
            let max = (n - i).min(258);
            let mut cand = head[hash3(d, i)] as usize;
            let mut steps = 0;
            while cand != 0 && steps < MAX_CHAIN {
                let p = cand - 1;
                if p >= i || i - p > WINDOW {
                    break;
                }
                let mut l = 0;
                while l < max && d[p + l] == d[i + l] {
                    l += 1;
                }
                if l > best_len {
                    best_len = l;
                    best_dist = i - p;
                    if l == max {
                        break;
                    }
                }
                let next = prev[p % WINDOW] as usize;
                if next >= cand {
                    break;
                }
                cand = next;
                steps += 1;
            }
        }
        if best_len >= 3 {
            let li = LEN_BASE
                .iter()
                .rposition(|&b| usize::from(b) <= best_len)
                .unwrap_or(0);
            w.lit(257 + li as u32);
            w.put(
                (best_len - usize::from(LEN_BASE[li])) as u32,
                u32::from(LEN_EXTRA[li]),
            );
            let di = DIST_BASE
                .iter()
                .rposition(|&b| usize::from(b) <= best_dist)
                .unwrap_or(0);
            w.code(di as u32, 5);
            w.put(
                (best_dist - usize::from(DIST_BASE[di])) as u32,
                u32::from(DIST_EXTRA[di]),
            );
            for k in 0..best_len {
                insert(&mut head, &mut prev, i + k);
            }
            i += best_len;
        } else {
            w.lit(u32::from(d[i]));
            insert(&mut head, &mut prev, i);
            i += 1;
        }
    }
    w.lit(256);
    w.finish()
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

/// Encode an 8-bit RGB image (`rgb.len() == width * height * 3`) as PNG.
///
/// # Panics
/// If the buffer length does not match the dimensions (internal API).
pub fn png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let stride = width as usize * 3;
    assert_eq!(
        rgb.len(),
        stride * height as usize,
        "png_rgb: buffer length must equal width*height*3"
    );
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    let mut sub = vec![0u8; stride];
    for row in rgb.chunks(stride.max(1)).take(height as usize) {
        for (k, s) in sub.iter_mut().enumerate() {
            *s = row[k].wrapping_sub(if k >= 3 { row[k - 3] } else { 0 });
        }
        let cost = |r: &[u8]| {
            r.iter()
                .map(|&b| u32::from((b as i8).unsigned_abs()))
                .sum::<u32>()
        };
        if cost(&sub) < cost(row) {
            raw.push(1);
            raw.extend_from_slice(&sub);
        } else {
            raw.push(0);
            raw.extend_from_slice(row);
        }
    }
    let mut z = vec![0x78, 0x01];
    z.extend(deflate(&raw));
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    for c in z.chunks(1 << 20) {
        chunk(&mut out, b"IDAT", c);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rd<'a> {
        d: &'a [u8],
        pos: usize,
    }
    impl Rd<'_> {
        fn bit(&mut self) -> u32 {
            let b = (self.d[self.pos / 8] >> (self.pos % 8)) & 1;
            self.pos += 1;
            u32::from(b)
        }
        fn bits(&mut self, n: u32) -> u32 {
            (0..n).fold(0, |a, k| a | (self.bit() << k))
        }
    }

    /// Minimal INFLATE: stored + fixed-Huffman blocks.
    fn inflate(d: &[u8]) -> Vec<u8> {
        let mut r = Rd { d, pos: 0 };
        let mut out: Vec<u8> = Vec::new();
        loop {
            let last = r.bit();
            match r.bits(2) {
                0 => {
                    r.pos = r.pos.div_ceil(8) * 8;
                    let len = r.bits(16) as usize;
                    r.bits(16);
                    for _ in 0..len {
                        out.push(r.bits(8) as u8);
                    }
                }
                1 => loop {
                    let (mut code, mut len) = (0u32, 0);
                    let sym = loop {
                        code = (code << 1) | r.bit();
                        len += 1;
                        match len {
                            7 if code <= 0x17 => break 256 + code,
                            8 if (0x30..=0xBF).contains(&code) => break code - 0x30,
                            8 if (0xC0..=0xC7).contains(&code) => break 280 + code - 0xC0,
                            9 if code >= 0x190 => break 144 + code - 0x190,
                            9.. => panic!("bad code"),
                            _ => {}
                        }
                    };
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let li = (sym - 257) as usize;
                        let l =
                            usize::from(LEN_BASE[li]) + r.bits(u32::from(LEN_EXTRA[li])) as usize;
                        let mut di = 0;
                        for _ in 0..5 {
                            di = (di << 1) | r.bit();
                        }
                        let di = di as usize;
                        let dist =
                            usize::from(DIST_BASE[di]) + r.bits(u32::from(DIST_EXTRA[di])) as usize;
                        for _ in 0..l {
                            out.push(out[out.len() - dist]);
                        }
                    }
                },
                t => panic!("unsupported block type {t}"),
            }
            if last == 1 {
                return out;
            }
        }
    }

    #[test]
    fn base64_rfc4648() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn checksums() {
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn deflate_round_trips() {
        let mut lcg = 12345u32;
        let random: Vec<u8> = (0..70_000)
            .map(|_| {
                lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (lcg >> 24) as u8
            })
            .collect();
        // a 40 KiB random block repeated: matches sit near (and beyond) the 32 KiB window
        let block = &random[..32_700];
        let far: Vec<u8> = block
            .iter()
            .chain(block)
            .chain(&block[..1000])
            .copied()
            .collect();
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            b"abc".to_vec(),
            (0..=255u8).collect(),
            vec![7u8; 100_000],
            b"abcabcabcabcabcabc".repeat(5000),
            far,
            random,
        ];
        for c in cases {
            assert!(
                inflate(&deflate(&c)) == c,
                "round trip failed for len {}",
                c.len()
            );
        }
    }

    #[test]
    fn png_structure() {
        let (w, h) = (50u32, 20u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| ((i / 150) * 3) as u8).collect();
        let p = png_rgb(w, h, &rgb);
        assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&p[8..16], b"\0\0\0\x0dIHDR");
        assert_eq!(u32::from_be_bytes(p[16..20].try_into().unwrap()), w);
        assert_eq!(u32::from_be_bytes(p[20..24].try_into().unwrap()), h);
        assert_eq!(&p[24..29], &[8, 2, 0, 0, 0]);
        let (mut pos, mut idat) = (8, Vec::new());
        let mut ended = false;
        while pos < p.len() {
            let len = u32::from_be_bytes(p[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &p[pos + 4..pos + 8];
            let data = &p[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(p[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&[kind, data]));
            if kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
            ended = kind == b"IEND";
            pos += 12 + len;
        }
        assert!(ended);
        assert_eq!(&idat[..2], &[0x78, 0x01]);
        let raw = inflate(&idat[2..idat.len() - 4]);
        assert_eq!(raw.len(), (h * (1 + w * 3)) as usize);
        assert_eq!(idat[idat.len() - 4..], adler32(&raw).to_be_bytes());
        for row in raw.chunks(1 + w as usize * 3) {
            assert!(row[0] <= 1);
        }
    }
}
