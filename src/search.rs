use crate::{
    context::Context,
    ingest::{Memory, entities, tokens},
    lexicon,
    svd::{Bits, Model},
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize)]
pub struct Index {
    pub docs: Vec<Memory>,
    pub catalog: crate::notes::Catalog,
    terms: FxHashMap<String, u32>,
    post: Vec<Vec<(u32, u32)>>,
    lengths: Vec<u32>,
    total: u64,
    entity_ids: FxHashMap<String, u32>,
    links: Vec<Vec<u32>>,
    doc_links: Vec<Vec<u32>>,
    edge_weights: Vec<f32>,
    model: Model,
    bits: Vec<Bits>,
    has_bits: Vec<bool>,
    static_bits: Vec<Bits>,
    specificity: Vec<f32>,
    context: Context,
}

pub struct Options {
    pub top_k: usize,
    pub half_life_days: Option<f64>,
    pub now: i64,
    pub project: Option<String>,
    pub note_type: Option<String>,
    pub include_superseded: bool,
    pub hint_project: Option<String>,
    pub hint_only: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            top_k: 10,
            half_life_days: None,
            now: crate::now(),
            project: None,
            note_type: None,
            include_superseded: false,
            hint_project: None,
            hint_only: false,
        }
    }
}
#[derive(Serialize)]
pub struct Hit<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub source: &'a str,
    pub tags: &'a [String],
    pub ts: i64,
    pub score: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<&'a str>,
}

fn counts(ids: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut bag = FxHashMap::<u32, u32>::default();
    for id in ids {
        *bag.entry(id).or_default() += 1;
    }
    let mut v: Vec<_> = bag.into_iter().collect();
    v.sort_unstable();
    v
}

impl Index {
    pub fn build(docs: Vec<Memory>, hybrid: bool) -> Self {
        let mut ix = Self::default();
        let bags: Vec<_> = docs.into_iter().map(|m| ix.insert(m, hybrid)).collect();
        if hybrid {
            ix.model = Model::fit(&bags, &ix.post.iter().map(Vec::len).collect::<Vec<_>>());
            let mut rows = vec![None; ix.terms.len()];
            for (word, &id) in &ix.terms {
                if let Some(mut row) = lexicon::word(word) {
                    let weight = lexicon::idf(ix.docs.len(), ix.post[id as usize].len());
                    row.iter_mut().for_each(|x| *x *= weight);
                    rows[id as usize] = Some(Box::new(row));
                }
            }
            for doc in &ix.docs {
                let mut sum = [0.; 128];
                let words = tokens(&doc.text);
                ix.specificity.push(ix.specificity(&words));
                for token in words {
                    if let Some(row) = &rows[ix.terms[&token] as usize] {
                        lexicon::add(&mut sum, row, 1.);
                    }
                }
                ix.static_bits
                    .push(lexicon::signature(&sum).unwrap_or_default());
            }
            ix.context = Context::fit(&ix.docs, &ix.terms, &ix.post, &ix.specificity);
            for bag in &bags {
                ix.encode(bag);
            }
        }
        ix
    }
    fn insert(&mut self, m: Memory, hybrid: bool) -> Vec<(u32, u32)> {
        let doc = self.docs.len() as u32;
        let mut words = tokens(&m.text);
        for tag in &m.tags {
            words.extend(tokens(tag));
        }
        words.extend(tokens(&m.source));
        if let Some(ts) = chrono::DateTime::from_timestamp(m.ts, 0) {
            words.push(ts.format("%Y-%m-%d").to_string());
        }
        let len = words.len() as u32;
        self.total += u64::from(len);
        self.lengths.push(len);
        let bag = counts(words.into_iter().map(|s| {
            if let Some(id) = self.terms.get(&s) {
                *id
            } else {
                let id = self.post.len() as u32;
                self.post.push(vec![]);
                self.terms.insert(s, id);
                id
            }
        }));
        for &(id, tf) in &bag {
            self.post[id as usize].push((doc, tf));
        }
        if hybrid {
            let mut edges = vec![];
            for ent in entities(&m) {
                let strength = if ent.starts_with('@')
                    || m.tags.iter().any(|tag| tag.eq_ignore_ascii_case(&ent))
                {
                    1.
                } else if ent
                    .get(..4)
                    .is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit()))
                {
                    0.4
                } else {
                    0.83
                };
                let id = *self.entity_ids.entry(ent).or_insert_with(|| {
                    self.edge_weights.push(strength);
                    self.links.push(vec![]);
                    (self.links.len() - 1) as u32
                });
                self.links[id as usize].push(doc);
                edges.push(id);
            }
            self.doc_links.push(edges);
        }
        self.docs.push(m);
        bag
    }
    fn encode(&mut self, bag: &[(u32, u32)]) {
        let code = self.model.encode(bag);
        self.has_bits.push(code.is_some());
        self.bits.push(code.unwrap_or_default());
    }
    pub fn add(&mut self, m: Memory) {
        if !self.docs.is_empty() && self.static_bits.is_empty() {
            self.insert(m, false);
            return;
        }
        let bag = self.insert(m, true);
        let words = tokens(&self.docs.last().unwrap().text);
        self.context.add(
            &words,
            &self.docs.last().unwrap().text,
            &self.terms,
            &self.post,
        );
        self.specificity.push(self.specificity(&words));
        self.static_bits
            .push(self.static_query(&words).unwrap_or_default());
        self.encode(&bag);
    }
    fn specificity(&self, words: &[String]) -> f32 {
        let n = self.docs.len() as f32;
        let mut info = 0.;
        let mut count = 0;
        for w in words
            .iter()
            .filter(|w| w.bytes().all(|b| b.is_ascii_alphabetic()))
        {
            let df = self.post[self.terms[w] as usize].len() as f32;
            info += ((n + 1.) / (df + 1.)).ln();
            count += 1;
        }
        ((1. + info / count.max(1) as f32) / (1. + n.ln_1p())).powf(1.5)
    }
    fn static_query(&self, words: &[String]) -> Option<Bits> {
        let mut sum = [0.; 128];
        for token in words {
            if let Some(row) = lexicon::word(token) {
                let df = self
                    .terms
                    .get(token)
                    .map_or(0, |&id| self.post[id as usize].len());
                lexicon::add(&mut sum, &row, lexicon::idf(self.docs.len(), df));
            }
        }
        lexicon::signature(&sum)
    }
    pub fn rank(&self) -> usize {
        self.model.rank
    }

    pub fn search(&self, query: &str, opt: &Options, hybrid: bool) -> Vec<(usize, f32)> {
        let n = self.docs.len();
        let k = opt.top_k.min(n);
        if k == 0 {
            return vec![];
        }
        let hybrid = hybrid && self.static_bits.len() == n;
        let words = tokens(query);
        let static_query = hybrid.then(|| self.static_query(&words)).flatten();
        let q = counts(words.iter().filter_map(|s| self.terms.get(s).copied()));
        if q.is_empty() && static_query.is_none() {
            return vec![];
        }
        let mut scores = vec![0f32; n];
        let avg = (self.total as f32 / n as f32).max(1.);
        let mut scale = 0.;
        for &(id, _) in &q {
            let post = &self.post[id as usize];
            let idf = ((n as f32 + 1.) / (post.len() as f32 + 0.5)).ln();
            scale += idf;
            for &(i, tf) in post {
                let i = i as usize;
                let tf = tf as f32;
                scores[i] += idf
                    * (0.5 + 2.2 * tf / (tf + 1.2 * (0.25 + 0.75 * self.lengths[i] as f32 / avg)));
            }
        }
        if hybrid {
            let inv = 1. / scale.max(f32::EPSILON);
            for s in &mut scores {
                *s *= inv;
            }
            let seeds = best(&scores, 8);

            if let Some(qbits) = self.model.encode(&q) {
                for (i, ((s, bits), &valid)) in scores
                    .iter_mut()
                    .zip(&self.bits)
                    .zip(&self.has_bits)
                    .enumerate()
                {
                    if valid {
                        let similarity = similarity(bits, &qbits);
                        *s *= 0.3 + self.specificity[i];
                        *s += 0.60 * self.specificity[i] * similarity * similarity;
                    }
                }
            }

            if let Some(query) = static_query {
                for (i, bits) in self.static_bits.iter().enumerate() {
                    if *bits != [0; 8] {
                        let similarity = similarity(bits, &query);
                        scores[i] += 6. * self.specificity[i] * (similarity - 0.18).max(0.);
                    }
                }
            }
            self.context.expand(&words, &self.specificity, &mut scores);
            let anchored = self.named_entity_boosts(&words, &scores);
            self.apply_feedback(&mut scores);
            if !self.catalog.notes.is_empty() {
                for &(doc, weight) in &seeds {
                    if let Some(i) = self.note_id(doc) {
                        for &neighbor in &self.catalog.neighbors[i] {
                            for j in self.catalog.notes[neighbor].docs.clone() {
                                scores[j] +=
                                    weight / (self.catalog.neighbors[i].len() as f32).sqrt();
                            }
                        }
                    }
                }
            }
            self.apply_entity_boosts(seeds, &mut scores);
            for (peer, weight) in anchored {
                scores[peer] += 1.6 * weight;
            }
            if let Some(days) = opt.half_life_days.filter(|d| d.is_finite() && *d > 0.) {
                for (score, doc) in scores.iter_mut().zip(&self.docs) {
                    let age = opt.now.saturating_sub(doc.ts).max(0) as f64;
                    let boost = 1. + 0.30 * (-age / (86400. * days)).exp2() as f32;
                    *score *= boost;
                }
            }
        }
        if opt.project.is_some()
            || opt.note_type.is_some()
            || opt.hint_only
            || !self.catalog.notes.is_empty()
        {
            let mut cursor = 0;
            let filtered = opt.project.is_some() || opt.note_type.is_some() || opt.hint_only;
            for note in &self.catalog.notes {
                if filtered {
                    scores[cursor..note.docs.start].fill(0.);
                }
                let excluded =
                    opt.project
                        .as_ref()
                        .is_some_and(|p| !note.project.eq_ignore_ascii_case(p))
                        || opt
                            .note_type
                            .as_ref()
                            .is_some_and(|t| !note.note_type.eq_ignore_ascii_case(t))
                        || (opt.hint_only
                            && (note.stale()
                                || !note.observations.iter().any(|o| {
                                    matches!(o.category.as_str(), "decision" | "gotcha")
                                })));
                let span = &mut scores[note.docs.clone()];
                if excluded {
                    span.fill(0.);
                } else {
                    let mut boost = if note.stale() && !opt.include_superseded {
                        0.1
                    } else {
                        1.
                    };
                    if opt.hint_project.as_ref().is_some_and(|p| {
                        note.project.eq_ignore_ascii_case(p)
                            || note
                                .path
                                .split('/')
                                .any(|part| part.trim_end_matches(".md").eq_ignore_ascii_case(p))
                    }) {
                        boost *= 1.75;
                    }
                    for s in span {
                        *s *= boost;
                    }
                }
                cursor = note.docs.end;
            }
            if filtered {
                scores[cursor..].fill(0.);
            }
        }
        if hybrid {
            return self.diverse_hits(&scores, k);
        }

        best(&scores, k)
    }

    pub fn note_id(&self, doc: usize) -> Option<usize> {
        let i = self.catalog.notes.partition_point(|n| n.docs.end <= doc);
        self.catalog
            .notes
            .get(i)
            .filter(|n| n.docs.contains(&doc))
            .map(|_| i)
    }

    pub fn hint(&self, query: &str, cwd: Option<&std::path::Path>, budget: usize) -> String {
        let project = cwd
            .and_then(|p| {
                p.ancestors()
                    .filter_map(|p| p.file_name()?.to_str())
                    .find(|name| self.catalog.project_keys.contains(&name.to_lowercase()))
            })
            .map(String::from);
        let opt = Options {
            top_k: 16,
            hint_project: project,
            hint_only: true,
            ..Default::default()
        };
        let words = tokens(query);
        let mut out = String::new();
        let mut seen = rustc_hash::FxHashSet::default();
        for (doc, _) in self.search(query, &opt, true) {
            let Some(i) = self.note_id(doc) else { continue };
            if !seen.insert(i) {
                continue;
            }
            let note = &self.catalog.notes[i];
            let mut candidates: Vec<_> = note
                .observations
                .iter()
                .filter(|o| matches!(o.category.as_str(), "decision" | "gotcha"))
                .map(|o| {
                    let text = o.text.to_lowercase();
                    (
                        words.iter().filter(|w| text.contains(w.as_str())).count(),
                        o,
                    )
                })
                .collect();
            candidates.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
            for (_, o) in candidates {
                let line = format!("[{}] {}\n", o.category, o.text);
                if line.len() <= budget - out.len() {
                    out.push_str(&line);
                    break;
                }
            }
        }
        out
    }

    fn named_entity_boosts(&self, words: &[String], scores: &[f32]) -> FxHashMap<usize, f32> {
        // Directly named, low-degree entities are reliable graph entry points.
        // The second edge must carry a different entity to reach a new note.
        let mut anchored = FxHashMap::<usize, f32>::default();
        for word in words {
            let Some(&anchor) = self.entity_ids.get(word) else {
                continue;
            };
            let mentions = &self.links[anchor as usize];
            if mentions.len() > 16
                || self
                    .terms
                    .get(word)
                    .is_some_and(|&id| self.post[id as usize].len() > 2 * mentions.len())
            {
                continue;
            }
            for &seed in mentions {
                for &edge in &self.doc_links[seed as usize] {
                    if edge == anchor || self.edge_weights[edge as usize] < 0.8 {
                        continue;
                    }
                    let peers = &self.links[edge as usize];
                    if !(2..=16).contains(&peers.len()) {
                        continue;
                    }
                    let weight = (1. + scores[seed as usize]) * self.edge_weights[edge as usize]
                        / ((1. + mentions.len() as f32).log2() * (1. + peers.len() as f32).log2())
                            .sqrt();
                    for &peer in peers {
                        if !mentions.contains(&peer) {
                            let v = anchored.entry(peer as usize).or_default();
                            *v = v.max(weight);
                        }
                    }
                }
            }
        }
        anchored
    }

    fn apply_feedback(&self, scores: &mut [f32]) {
        for (seed, strength) in self.diverse_hits(scores, 4) {
            for (peer, overlap) in self.context.neighbors(seed) {
                let affinity =
                    if self.static_bits[seed] == [0; 8] || self.static_bits[peer] == [0; 8] {
                        0.
                    } else {
                        similarity(&self.static_bits[seed], &self.static_bits[peer])
                    };
                let evidence =
                    strength * overlap.sqrt() * (0.4 + affinity) * self.specificity[peer];
                scores[peer] += 1.3 * evidence;
            }
        }
    }

    fn apply_entity_boosts(&self, seeds: Vec<(usize, f32)>, scores: &mut [f32]) {
        let mut boosts = FxHashMap::<usize, f32>::default();
        for (seed, weight) in seeds {
            if weight < 0.27 {
                continue;
            }
            for &entity in &self.doc_links[seed] {
                let peers = &self.links[entity as usize];
                if !(2..=64).contains(&peers.len()) {
                    continue;
                }
                let boost = 1.55 * weight * self.edge_weights[entity as usize]
                    / (1. + 0.12 * (peers.len() as f32).log2());
                for &peer in peers {
                    if peer as usize != seed {
                        let v = boosts.entry(peer as usize).or_default();
                        *v = v.max(boost);
                    }
                }
            }
        }
        for (i, b) in boosts {
            scores[i] = scores[i].max(b + 0.45 * scores[i]);
        }
    }

    fn diverse_hits(&self, scores: &[f32], k: usize) -> Vec<(usize, f32)> {
        const REPEATED: f32 = 0.35;
        let mut hits = best(scores, k);
        let groups = &self.context.groups;
        let mut seen = rustc_hash::FxHashSet::default();
        if hits.iter().all(|&(i, _)| seen.insert(groups[i])) {
            return hits;
        }
        // The kth raw hit still qualifies at its discounted score. Below that
        // floor even a group winner cannot enter the top k.
        let floor = hits.last().unwrap().1 * REPEATED;
        let mut winners = FxHashMap::<u64, (usize, f32)>::default();
        for (i, &s) in scores.iter().enumerate() {
            if s.is_finite() && s >= floor && s > 0. {
                let best = winners.entry(groups[i]).or_insert((i, s));
                if s > best.1 {
                    *best = (i, s);
                }
            }
        }
        hits.retain(|&(i, _)| winners.get(&groups[i]).is_none_or(|w| w.0 != i));
        hits.iter_mut().for_each(|x| x.1 *= REPEATED);
        hits.extend(winners.into_values());
        truncate_best(hits, k)
    }

    // Budget covers UTF-8 text payload, estimated at four bytes per token.
    pub fn hits<'a>(&'a self, ranks: &[(usize, f32)], budget: usize) -> Vec<Hit<'a>> {
        let mut left = budget.saturating_mul(4);
        let mut hits = Vec::new();
        for &(i, score) in ranks {
            let m = &self.docs[i];
            let text = crate::utf8_prefix(&m.text, left);
            if text.is_empty() {
                break;
            }
            let n = self.note_id(i).map(|id| &self.catalog.notes[id]);
            hits.push(Hit {
                project: n.map(|n| n.project.as_str()),
                note_type: n.map(|n| n.note_type.as_str()),
                status: n.map(|n| n.status.as_str()),
                title: n.map(|n| n.title.as_str()),
                id: &m.id,
                text,
                source: &m.source,
                tags: &m.tags,
                ts: m.ts,
                score,
            });
            left -= text.len();
        }
        hits
    }
}

fn similarity(a: &Bits, b: &Bits) -> f32 {
    let distance: u32 = a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum();
    (1. - distance as f32 / 256.).max(0.)
}

fn truncate_best(mut hits: Vec<(usize, f32)>, k: usize) -> Vec<(usize, f32)> {
    let order = |a: &(usize, f32), b: &(usize, f32)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
    if hits.len() > k {
        hits.select_nth_unstable_by(k, order);
        hits.truncate(k);
    }
    hits.sort_unstable_by(order);
    hits
}

fn best(scores: &[f32], k: usize) -> Vec<(usize, f32)> {
    if k == 0 {
        return vec![];
    }
    if k > 64 {
        let found: Vec<_> = scores
            .iter()
            .copied()
            .enumerate()
            .filter(|x| x.1.is_finite() && x.1 > 0.)
            .collect();
        return truncate_best(found, k);
    }
    let mut best: Vec<(usize, f32)> = Vec::with_capacity(k + 1);
    for (i, &s) in scores.iter().enumerate() {
        if s > 0. {
            if (best.len() == k && best[k - 1].1 >= s) || !s.is_finite() {
                continue;
            }
            let pos = best.partition_point(|x: &(usize, f32)| x.1 >= s);
            best.insert(pos, (i, s));
            if best.len() > k {
                best.pop();
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linked_rare_words_bridge_two_notes_without_a_model() {
        let docs = [
            "quire binding folios",
            "folios need cotton",
            "daily errands",
        ]
        .iter()
        .enumerate()
        .map(|(i, s)| Memory {
            id: i.to_string(),
            text: s.to_string(),
            tags: vec![],
            source: String::new(),
            ts: 86400 * i as i64,
        })
        .collect();
        let ix = Index::build(docs, true);
        assert_eq!(ix.rank(), 0);
        let opts = Options::default();
        assert_eq!(
            ix.search("quire", &opts, true)
                .iter()
                .map(|x| x.0)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(ix.search("quire", &opts, false).len(), 1);
    }

    #[test]
    fn search_handles_nan_half_life_k_over_64_diversity_and_empty_queries() {
        let mut docs: Vec<Memory> = (0..110)
            .map(|i| Memory {
                id: format!("dup-{i}"),
                text: "cobalt turbine calibration checklist".into(),
                tags: vec![],
                source: format!("log-{i}"),
                ts: 1000 + i as i64,
            })
            .collect();
        docs.push(Memory {
            id: "distinct".into(),
            text: "cobalt turbine torque specification".into(),
            tags: vec![],
            source: "spec.md".into(),
            ts: 2000,
        });
        let mut ix = Index::build(docs, true);
        // NaN and zero half_life_days must not panic
        for bad in [f64::NAN, 0.0, -5.0, f64::INFINITY] {
            let opt = Options {
                half_life_days: Some(bad),
                now: 2000,
                ..Default::default()
            };
            let res = ix.search("cobalt turbine", &opt, true);
            assert!(!res.is_empty());
        }
        // k > 64 exercises truncate_best path
        let big = ix.search(
            "cobalt",
            &Options {
                top_k: 70,
                ..Default::default()
            },
            true,
        );
        assert_eq!(big.len(), 70);
        // Empty, stopword-only, and top_k == 0 return empty
        assert!(ix.search("", &Options::default(), true).is_empty());
        assert!(ix.search("the and of", &Options::default(), true).is_empty());
        assert!(
            ix.search(
                "cobalt",
                &Options {
                    top_k: 0,
                    ..Default::default()
                },
                true,
            )
            .is_empty()
        );
        // diverse_hits promotes distinct sentence group above discounted duplicates
        let top2 = ix.search(
            "cobalt turbine",
            &Options {
                top_k: 2,
                ..Default::default()
            },
            true,
        );
        assert!(top2.iter().any(|&(i, _)| ix.docs[i].id == "distinct"));
        // Index::add keeps parallel vec lengths aligned
        ix.add(Memory {
            id: "added".into(),
            text: "zirconium waveguide resonator".into(),
            tags: vec![],
            source: "journal".into(),
            ts: 3000,
        });
        assert_eq!(ix.docs.len(), ix.static_bits.len());
        assert_eq!(ix.docs.len(), ix.specificity.len());
        let added_hits = ix.search("zirconium waveguide", &Options::default(), true);
        assert_eq!(ix.docs[added_hits[0].0].id, "added");
        // Empty index search returns empty
        let empty = Index::build(vec![], true);
        assert!(empty.search("anything", &Options::default(), true).is_empty());
    }
}
