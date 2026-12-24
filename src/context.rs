// Expand a term through words that share independent sentence contexts.
// Repeated boilerplate contributes one observation per unique word window.
use crate::ingest::{Memory, tokens};
use rust_stemmers::{Algorithm, Stemmer};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};

#[derive(Default, Serialize, Deserialize)]
pub struct Context {
    stems: FxHashMap<String, u32>,
    postings: Vec<Vec<u32>>,
    idf: Vec<f32>,
    edges: Vec<Vec<(u32, f32)>>,
    inv_norm: Vec<f32>,
    pub groups: Vec<u64>,
    doc_terms: Vec<Vec<u32>>,
}

impl Context {
    pub fn fit(
        docs: &[Memory],
        terms: &FxHashMap<String, u32>,
        post: &[Vec<(u32, u32)>],
        specificity: &[f32],
    ) -> Self {
        let mut model = Self::default();
        let stemmer = Stemmer::create(Algorithm::English);
        let mut families = vec![None; terms.len()];
        // Assign stable IDs in corpus order.
        let mut vocab: Vec<_> = terms.iter().collect();
        vocab.sort_unstable_by_key(|(_, id)| **id);
        for (word, &id) in vocab {
            if word.len() > 1 && word.bytes().all(|b| b.is_ascii_lowercase()) {
                let stem = stemmer.stem(word);
                let next = model.stems.len() as u32;
                families[id as usize] = Some(*model.stems.entry(stem.into_owned()).or_insert(next));
            }
        }
        let n = model.stems.len();
        model.postings.resize_with(n, Vec::new);
        const MAX_PAIRS: usize = 2_000_000;
        let mut support = vec![0u32; n];
        let mut pairs = FxHashMap::<(u32, u32), u32>::default();
        let mut seen = FxHashSet::<u64>::default();
        let mut doc_terms = Vec::with_capacity(docs.len());
        for (doc, memory) in docs.iter().enumerate() {
            let mut bag = vec![];
            let group = sentence_group(&memory.text, terms, post, docs.len(), |sentence| {
                let words: Vec<_> = sentence
                    .iter()
                    .filter_map(|w| terms.get(w).and_then(|&id| families[id as usize]))
                    .collect();
                bag.extend_from_slice(&words);
                for window in words.chunks(16) {
                    let mut key = window.to_vec();
                    key.sort_unstable();
                    key.dedup();
                    let mut hash = FxHasher::default();
                    key.hash(&mut hash);
                    if !seen.insert(hash.finish()) {
                        continue;
                    }
                    if pairs.len() >= MAX_PAIRS {
                        continue;
                    }
                    for (i, &a) in key.iter().enumerate() {
                        support[a as usize] += 1;
                        for &b in &key[i + 1..] {
                            *pairs.entry((a, b)).or_default() += 1;
                        }
                    }
                }
            });
            model.groups.push(group);
            bag.sort_unstable();
            bag.dedup();
            for &id in &bag {
                model.postings[id as usize].push(doc as u32);
            }
            doc_terms.push(bag);
        }
        model.idf = model
            .postings
            .iter()
            .map(|p| ((docs.len() + 1) as f32 / (p.len() + 1) as f32).ln())
            .collect();
        model.inv_norm = doc_terms.iter().map(|bag| model.inv_norm(bag)).collect();
        model.doc_terms = doc_terms;
        // Bound query work on frequent stems. BM25 and the bit scan retain all documents.
        for posting in &mut model.postings {
            if posting.len() > 96 {
                let impact = |id: u32| model.inv_norm[id as usize] * specificity[id as usize];
                posting.select_nth_unstable_by(96, |&a, &b| {
                    impact(b).total_cmp(&impact(a)).then(a.cmp(&b))
                });
                posting.truncate(96);
                posting.sort_unstable();
            }
        }
        let mut edges = vec![vec![]; n];
        for ((a, b), count) in pairs {
            let weight =
                count as f32 / ((support[a as usize] as f32) * (support[b as usize] as f32)).sqrt();
            edges[a as usize].push((b, weight));
            edges[b as usize].push((a, weight));
        }
        model.edges = vec![vec![]; n];
        for (i, neighbors) in edges.iter_mut().enumerate() {
            neighbors.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            neighbors.truncate(12);
            let norm = neighbors
                .iter()
                .map(|&(_, w)| w * w)
                .sum::<f32>()
                .sqrt()
                .max(1e-6);
            for &(j, w) in neighbors.iter() {
                model.edges[i].push((j, w / norm));
                model.edges[j as usize].push((i as u32, w / norm));
            }
        }
        for neighbors in &mut model.edges {
            neighbors.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
            neighbors.dedup_by_key(|e| e.0);
            neighbors.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            neighbors.truncate(12);
        }
        model
    }

    fn known(&self, words: &[String]) -> Vec<u32> {
        let stemmer = Stemmer::create(Algorithm::English);
        let mut ids: Vec<_> = words
            .iter()
            .filter_map(|w| self.stems.get(stemmer.stem(w).as_ref()).copied())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    fn inv_norm(&self, ids: &[u32]) -> f32 {
        1. / ids
            .iter()
            .map(|&id| self.idf[id as usize].powi(2))
            .sum::<f32>()
            .sqrt()
            .max(1.)
    }
    pub fn add(
        &mut self,
        words: &[String],
        text: &str,
        terms: &FxHashMap<String, u32>,
        post: &[Vec<(u32, u32)>],
    ) {
        self.groups.push(sentence_group(
            text,
            terms,
            post,
            self.inv_norm.len() + 1,
            |_| {},
        ));
        let ids = self.known(words);
        let doc = self.inv_norm.len() as u32;
        self.inv_norm.push(self.inv_norm(&ids));
        for &id in &ids {
            self.postings[id as usize].push(doc);
        }
        self.doc_terms.push(ids);
    }

    pub fn neighbors(&self, seed: usize) -> FxHashMap<usize, f32> {
        let mut peers = FxHashMap::default();
        for &id in &self.doc_terms[seed] {
            let i = id as usize;
            let post = &self.postings[i];
            if self.idf[i] < 2. && self.groups.len() > 64 {
                continue;
            }
            let w = self.idf[i].powi(2) * self.inv_norm[seed];
            for &doc in post {
                let j = doc as usize;
                if self.groups[seed] != self.groups[j] {
                    *peers.entry(j).or_default() += w * self.inv_norm[j];
                }
            }
        }
        peers
    }
    pub fn expand(&self, words: &[String], specificity: &[f32], score: &mut [f32]) {
        let query = self.known(words);
        let norm = self.inv_norm(&query);
        let mut weights = FxHashMap::<u32, f32>::default();
        for id in query {
            let w = norm * self.idf[id as usize];
            for &(other, sim) in &self.edges[id as usize] {
                *weights.entry(other).or_default() += w * sim;
            }
        }
        for (id, w) in weights {
            let i = id as usize;
            let w = w * self.idf[i];
            for &doc in &self.postings[i] {
                let doc = doc as usize;
                score[doc] += 2.2 * specificity[doc] * w * self.inv_norm[doc];
            }
        }
    }
}

fn sentence_group(
    text: &str,
    terms: &FxHashMap<String, u32>,
    post: &[Vec<(u32, u32)>],
    n: usize,
    mut visit: impl FnMut(&[String]),
) -> u64 {
    let mut best = f32::NEG_INFINITY;
    let mut key = 0;
    for sentence in text.split_terminator(['.', '?', '!', '\n']) {
        let words = tokens(sentence);
        visit(&words);
        let mut sum = 0.;
        let mut count = 0;
        for word in &words {
            if word.bytes().all(|b| b.is_ascii_alphabetic())
                && let Some(&id) = terms.get(word)
            {
                sum += ((n + 1) as f32 / (1 + post[id as usize].len()) as f32).ln();
                count += 1;
            }
        }
        // A rare fragment of a filename should not stand in for a whole sentence.
        let info = sum / (2 + count) as f32;
        if info > best {
            best = info;
            let mut hash = FxHasher::default();
            words.hash(&mut hash);
            key = hash.finish();
        }
    }
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_edges_stay_bounded_and_deduped_on_hub_stems() {
        let mut docs = Vec::new();
        let mut terms = FxHashMap::default();
        let mut post = Vec::new();
        for i in 0..400usize {
            let unique = format!("term{}", (b'a' + (i / 26) as u8) as char);
            let unique = format!("{unique}{}", (b'a' + (i % 26) as u8) as char);
            let text = format!("hubword {unique}");
            for w in ["hubword", unique.as_str()] {
                let id = *terms.entry(w.to_owned()).or_insert_with(|| {
                    post.push(vec![]);
                    (post.len() - 1) as u32
                });
                post[id as usize].push((i as u32, 1));
            }
            docs.push(Memory {
                id: format!("d{i}"),
                ts: i as i64,
                text,
                tags: vec![],
                source: String::new(),
            });
        }
        let specificity = vec![1.0f32; docs.len()];
        let model = Context::fit(&docs, &terms, &post, &specificity);
        let hub_id = model.stems["hubword"] as usize;
        assert!(model.edges[hub_id].len() <= 12);
        let mut seen = FxHashSet::default();
        for &(nbr, _) in &model.edges[hub_id] {
            assert!(seen.insert(nbr), "duplicate neighbor {nbr}");
        }
    }
}
