use memka::{
    ingest::{Memory, tokens},
    search::{Index, Options},
};
pub struct Grep {
    lines: Vec<String>,
}
impl Grep {
    pub fn new(docs: &[Memory]) -> Self {
        Self {
            lines: docs
                .iter()
                .map(|d| format!("{} {} {}", d.text, d.source, d.tags.join(" ")).to_lowercase())
                .collect(),
        }
    }
    pub fn search(&self, query: &str, k: usize) -> Vec<usize> {
        let mut terms = tokens(query);
        terms.sort_unstable();
        terms.dedup();
        let mut top: Vec<(usize, usize)> = vec![];
        for (i, text) in self.lines.iter().enumerate() {
            let score = terms.iter().filter(|t| text.contains(t.as_str())).count();
            if score > 0 && (top.len() < k || top[k - 1].1 < score) {
                let pos = top.partition_point(|x| x.1 >= score);
                top.insert(pos, (i, score));
                top.truncate(k);
            }
        }
        top.into_iter().map(|x| x.0).collect()
    }
}
pub fn lexical(ix: &Index, q: &str) -> Vec<usize> {
    ix.search(q, &Options::default(), false)
        .into_iter()
        .map(|x| x.0)
        .collect()
}
