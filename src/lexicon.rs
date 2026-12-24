use crate::svd::Bits;
use std::cmp::Ordering;

const TABLE: &[u8] = include_bytes!("lexicon.bin");
pub type Row = [f32; 128];

fn u32_at(offset: usize) -> u32 {
    u32::from_le_bytes(TABLE[offset..offset + 4].try_into().unwrap())
}

fn lookup(word: &str, continuation: bool) -> Option<usize> {
    let n = u32_at(0) as usize;
    let keys = 4 * (n + 2);
    let prefix = if continuation { "##" } else { "" };
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let start = keys + u32_at(4 + 4 * mid) as usize;
        let end = keys + u32_at(8 + 4 * mid) as usize;
        match TABLE[start..end]
            .iter()
            .copied()
            .cmp(prefix.bytes().chain(word.bytes()))
        {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

pub fn word(text: &str) -> Option<Row> {
    if text.is_empty() || text.len() > 100 || !text.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let n = u32_at(0) as usize;
    let scales = 4 * (n + 2) + u32_at(4 + 4 * n) as usize;
    let mut row = [0.; 128];
    let mut start = 0;
    while start < text.len() {
        // Greedy longest-match WordPiece. Reject the whole word on an unknown piece.
        let (end, id) = (start + 1..=text.len())
            .rev()
            .find_map(|end| lookup(&text[start..end], start > 0).map(|id| (end, id)))?;
        let scale = f32::from_bits(u32_at(scales + 4 * id));
        let offset = scales + 4 * n + 64 * id;
        for (pair, &packed) in row
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(&TABLE[offset..offset + 64])
        {
            pair[0] += ((packed << 4) as i8 >> 4) as f32 * scale;
            pair[1] += (packed as i8 >> 4) as f32 * scale;
        }
        start = end;
    }
    Some(row)
}

pub fn add(sum: &mut Row, term: &Row, weight: f32) {
    for (x, y) in sum.iter_mut().zip(term) {
        *x += weight * y;
    }
}

pub fn idf(n: usize, df: usize) -> f32 {
    1. + 0.12 * (((n + 1) as f32 / (df + 1) as f32).ln()).min(9.)
}

// Four signed Hadamard rotations preserve angular similarity after thresholding.
pub fn signature(sum: &Row) -> Option<Bits> {
    if sum.iter().all(|v| *v == 0.) {
        return None;
    }
    let mut bits = [0; 8];
    let mut rng = 427183u64;
    for pair in bits.as_chunks_mut::<2>().0 {
        let mut row = *sum;
        for chunk in row.as_chunks_mut::<64>().0 {
            let signs = crate::svd::random(&mut rng);
            for (i, x) in chunk.iter_mut().enumerate() {
                if (signs >> i) & 1 != 0 {
                    *x = -*x;
                }
            }
        }
        crate::svd::hadamard(&mut row);
        for (i, v) in row.iter().enumerate() {
            pair[i / 64] |= u64::from(*v > 0.) << (i % 64);
        }
    }
    Some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_lexicon_header_and_layout_are_consistent() {
        assert!(TABLE.len() >= 8);
        let n = u32_at(0) as usize;
        assert_eq!(n, 26503);
        let keys_offset = 4 * (n + 2);
        let total_key_bytes = u32_at(4 + 4 * n) as usize;
        assert_eq!(TABLE.len(), keys_offset + total_key_bytes + 68 * n);
        assert!(word("memory").is_some());
    }
}
