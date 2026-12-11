use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

// Randomized truncated SVD of the sparse term-by-memory TF-IDF matrix.
// The small symmetric eigensolver below comes from popgrep (see NOTICE).
const D: usize = 32;
const K: usize = 24;
pub type Bits = [u64; 8];
type Row = [f32; D];

#[derive(Default, Serialize, Deserialize)]
pub struct Model {
    terms: FxHashMap<u32, (f32, Row)>,
    pub rank: usize,
}

pub(crate) fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut x = *state;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

pub(crate) fn hadamard<const N: usize>(row: &mut [f32; N]) {
    let mut width = 1;
    while width < N {
        for block in row.chunks_exact_mut(2 * width) {
            let (left, right) = block.split_at_mut(width);
            for (a, b) in left.iter_mut().zip(right) {
                (*a, *b) = (*a + *b, *a - *b);
            }
        }
        width *= 2;
    }
}

fn add(dst: &mut Row, src: &Row, weight: f32) {
    for (x, y) in dst.iter_mut().zip(src) {
        *x += weight * y;
    }
}

fn orthogonalize(rows: &mut [Row]) {
    for j in 0..D {
        for k in 0..j {
            let dot = rows.iter().map(|r| r[k] * r[j]).sum::<f32>();
            for row in rows.iter_mut() {
                row[j] -= dot * row[k];
            }
        }
        let norm = rows.iter().map(|r| r[j] * r[j]).sum::<f32>().sqrt();
        let inv = if norm > 1e-4 { 1. / norm } else { 0. };
        for row in rows.iter_mut() {
            row[j] *= inv;
        }
    }
}

impl Model {
    pub fn fit(docs: &[Vec<(u32, u32)>], df: &[usize]) -> Self {
        if docs.len() < 3 {
            return Self::default();
        }
        let mut vocab: Vec<_> = df
            .iter()
            .enumerate()
            .filter(|&(_, v)| *v >= 2 && *v < docs.len())
            .map(|(i, &v)| {
                let idf = ((1. + docs.len() as f32) / (1. + v as f32)).ln() + 1.;
                (i, idf, (v as f32).sqrt() * idf * idf)
            })
            .collect();
        vocab.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        vocab.truncate(3072);
        if vocab.len() < 3 {
            return Self::default();
        }
        let mut lookup = vec![None; df.len()];
        for (t, &(id, idf, _)) in vocab.iter().enumerate() {
            lookup[id] = Some((t, idf));
        }
        let mut cols: Vec<Vec<_>> = docs
            .iter()
            .map(|bag| {
                let mut col: Vec<_> = bag
                    .iter()
                    .filter_map(|&(id, tf)| {
                        lookup[id as usize].map(|(t, w)| (t, w * (1. + (tf as f32).ln())))
                    })
                    .collect();
                let norm = col.iter().map(|&(_, w)| w * w).sum::<f32>().sqrt();
                for (_, w) in &mut col {
                    *w /= norm;
                }
                col
            })
            .collect();
        // Normalize term rows as well as document columns. A hundred repeated
        // status updates should not erase a private term observed in two notes.
        let mut mass = vec![0f32; vocab.len()];
        for col in &cols {
            for &(t, w) in col {
                mass[t] += w * w;
            }
        }
        for x in &mut mass {
            *x = 1. / x.sqrt().max(1e-8);
        }
        for col in &mut cols {
            for (t, w) in col {
                *w *= mass[*t];
            }
        }
        // Y=AΩ, followed by one power iteration Y=A(AᵀQ).
        let mut q = vec![[0.; D]; vocab.len()];
        let mut rng = 7619275;
        for col in &cols {
            let bits = random(&mut rng);
            let omega = std::array::from_fn(|i| if bits & (1 << i) == 0 { -1. } else { 1. });
            for &(t, w) in col {
                add(&mut q[t], &omega, w);
            }
        }
        orthogonalize(&mut q);
        let mut y = vec![[0.; D]; vocab.len()];
        for col in &cols {
            let mut z = [0.; D];
            for &(t, w) in col {
                add(&mut z, &q[t], w);
            }
            for &(t, w) in col {
                add(&mut y[t], &z, w);
            }
        }
        orthogonalize(&mut y);
        // Eigenvectors of (QᵀA)(QᵀA)ᵀ give the left singular basis within Q.
        let mut gram = [[0f64; D]; D];
        for col in &cols {
            let mut z = [0.; D];
            for &(t, w) in col {
                add(&mut z, &y[t], w);
            }
            for i in 0..D {
                for j in 0..=i {
                    gram[i][j] += f64::from(z[i]) * f64::from(z[j]);
                }
            }
        }
        for i in 0..D {
            for j in 0..i {
                gram[j][i] = gram[i][j];
            }
        }
        let (vals, axes) = jacobi_eigen_symmetric(gram.as_flattened_mut(), D);
        let mut order: Vec<_> = (0..D).filter(|&i| vals[i] > 1e-6).collect();
        order.sort_by(|&i, &j| vals[j].total_cmp(&vals[i]));
        order.truncate(K.min(vocab.len().div_ceil(2)).min(docs.len().div_ceil(2)));
        let mut basis = Vec::with_capacity(y.len());
        for qrow in y {
            let mut row = [0.; D];
            for (d, &k) in order.iter().enumerate() {
                row[d] = (0..D).map(|j| qrow[j] * axes[j * D + k] as f32).sum();
            }
            basis.push(row);
        }
        // Fold every term into the fitted space using its document contexts.
        // This includes private names too rare for the SVD training vocabulary.
        let mut means = vec![[0.; D]; df.len()];
        for (col, bag) in cols.iter().zip(docs) {
            let mut context = [0.; D];
            for &(tid, w) in col {
                add(&mut context, &basis[tid], w);
            }
            for &(id, tf) in bag {
                add(&mut means[id as usize], &context, 1. + (tf as f32).ln());
            }
        }
        let mut terms = FxHashMap::default();
        for (id, mut row) in means.into_iter().enumerate() {
            let norm = row.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 1e-8 {
                for v in &mut row {
                    *v /= norm;
                }
                let idf = ((docs.len() + 1) as f32 / (df[id] + 1) as f32).ln() + 1.;
                terms.insert(id as u32, (idf, row));
            }
        }
        Self {
            terms,
            rank: order.len(),
        }
    }

    pub fn encode(&self, bag: &[(u32, u32)]) -> Option<Bits> {
        let mut latent = [0.; D];
        for &(id, tf) in bag {
            if let Some((idf, row)) = self.terms.get(&id) {
                add(&mut latent, row, idf * (1. + (tf as f32).ln()));
            }
        }
        if !latent.iter().any(|v| v.abs() > 1e-8) {
            return None;
        }
        // Sixteen independently signed Hadamard rotations give 512 sign bits.
        let mut bits = [0; 8];
        let mut rng = 99347;
        for plane in 0..16 {
            let signs = random(&mut rng);
            let mut x = latent;
            for (i, v) in x.iter_mut().enumerate() {
                if signs & (1 << i) != 0 {
                    *v = -*v;
                }
            }
            hadamard(&mut x);
            for (i, v) in x.iter().enumerate() {
                bits[plane / 2] |= u64::from(*v > 0.) << ((plane % 2) * D + i);
            }
        }
        Some(bits)
    }
}
fn jacobi_eigen_symmetric(a: &mut [f64], n: usize) -> (Vec<f64>, Vec<f64>) {
    let mut v = vec![0.0f64; n * n];
    for i in 0..n {
        v[i * n + i] = 1.0;
    }

    let max_sweeps = 12;
    for _sweep in 0..max_sweeps {
        let mut max_off = 0.0f64;
        for p in 0..n {
            for q in (p + 1)..n {
                let apq = a[p * n + q];
                let abs_apq = apq.abs();
                if abs_apq > max_off {
                    max_off = abs_apq;
                }
                if abs_apq < 1e-10 {
                    continue;
                }
                let app = a[p * n + p];
                let aqq = a[q * n + q];
                let tau = (aqq - app) / (2.0 * apq);
                let t = if tau >= 0.0 {
                    1.0 / (tau + (1.0 + tau * tau).sqrt())
                } else {
                    -1.0 / (-tau + (1.0 + tau * tau).sqrt())
                };
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;

                a[p * n + p] = app - t * apq;
                a[q * n + q] = aqq + t * apq;
                a[p * n + q] = 0.0;
                a[q * n + p] = 0.0;

                for r in 0..n {
                    if r != p && r != q {
                        let arp = a[r * n + p];
                        let arq = a[r * n + q];
                        let new_rp = c * arp - s * arq;
                        let new_rq = s * arp + c * arq;
                        a[r * n + p] = new_rp;
                        a[p * n + r] = new_rp;
                        a[r * n + q] = new_rq;
                        a[q * n + r] = new_rq;
                    }
                }
                for r in 0..n {
                    let vrp = v[r * n + p];
                    let vrq = v[r * n + q];
                    v[r * n + p] = c * vrp - s * vrq;
                    v[r * n + q] = s * vrp + c * vrq;
                }
            }
        }
        if max_off < 1e-8 {
            break;
        }
    }

    let eigvals = (0..n).map(|i| a[i * n + i]).collect();
    (eigvals, v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trained_synonyms_are_closer_than_an_unrelated_topic() {
        let docs = vec![
            vec![(0, 1), (1, 1)],
            vec![(0, 1), (2, 1)],
            vec![(1, 1), (2, 1)],
            vec![(3, 1), (4, 1)],
            vec![(3, 1), (5, 1)],
            vec![(4, 1), (5, 1)],
        ];
        let model = Model::fit(&docs, &[2; 6]);
        let bits = |id| model.encode(&[(id, 1)]).unwrap();
        let distance = |a: Bits, b: Bits| {
            a.iter()
                .zip(b)
                .map(|(x, y)| (x ^ y).count_ones())
                .sum::<u32>()
        };
        assert_eq!(std::mem::size_of::<Bits>(), 64);
        assert!(distance(bits(0), bits(1)) < distance(bits(0), bits(5)));
        assert!(model.encode(&[(100, 1)]).is_none());
    }
}
