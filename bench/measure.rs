mod baseline;
use baseline::{Grep, lexical};
use memka::{
    Result,
    ingest::{entities, tokens},
    search::{Index, Options},
    store::{Store, read_corpus},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    hint::black_box,
    path::Path,
    time::Instant,
};

#[derive(Deserialize)]
struct Query {
    kind: String,
    query: String,
    gold: String,
    bridge: Option<String>,
}
fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.
}
fn percentile(samples: &mut [f64], q: f64) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[((samples.len() - 1) as f64 * q).round() as usize]
}

fn evaluate(qs: &[Query], ids: &[String], search: impl Fn(&str) -> Vec<usize>) -> Value {
    let mut ranks = BTreeMap::<&str, Vec<usize>>::new();
    let mut times = vec![];
    let mut details = vec![];
    for (qidx, q) in qs.iter().enumerate() {
        let result = search(&q.query);
        let rank = result
            .iter()
            .position(|&i| ids[i] == q.gold)
            .map_or(0, |i| i + 1);
        ranks.entry(&q.kind).or_default().push(rank);
        ranks.entry("all").or_default().push(rank);
        details.push(json!({"query":qidx,"rank":rank}));
    }
    // One untimed pass above. Rotate query order to keep timing order independent of family.
    for pass in 0..7 {
        for i in 0..qs.len() {
            let q = &qs[(i * 17 + pass) % qs.len()];
            let t = Instant::now();
            black_box(search(black_box(&q.query)));
            times.push(ms(t));
        }
    }
    let scores:BTreeMap<_,_>=ranks.into_iter().map(|(kind,r)|{
        let hits=r.iter().filter(|&&n|n>0 && n<=5).count();
        let sum=r.iter().filter(|&&n|n>0 && n<=10).map(|&n|1./n as f64).sum::<f64>();
        (kind,json!({"hits_at_5":hits,"queries":r.len(),"recall_at_5":hits as f64/r.len() as f64,"mrr_at_10":sum/r.len() as f64}))
    }).collect();
    json!({"quality":scores,"query_p50_ms":percentile(&mut times,0.5),"query_p95_ms":percentile(&mut times,0.95),"query_ranks":details})
}
fn main() -> Result<()> {
    let dir = std::env::args().nth(1).ok_or("measure FIXTURE_DIR")?;
    let dir = Path::new(&dir);
    let root = dir.join("corpus");
    let qs: Vec<Query> = serde_json::from_slice(&fs::read(dir.join("queries.json"))?)?;
    assert_eq!(qs.len(), 60);
    // Validate against every searchable field; also include stopwords in the lexical audit.
    let docs = read_corpus(&root)?;
    let ids: Vec<_> = docs.iter().map(|d| d.id.clone()).collect();
    let unique: HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), docs.len());
    for q in &qs {
        let doc = docs.iter().find(|d| d.id == q.gold).unwrap();
        if let Some(bridge) = &q.bridge {
            let bridge = docs.iter().find(|m| m.id == *bridge).unwrap();
            assert_ne!(doc.id, bridge.id);
            let edges = entities(bridge);
            let answer = entities(doc);
            assert!(
                edges
                    .iter()
                    .any(|e| e.starts_with('@') && answer.contains(e))
            );
            let city = bridge
                .text
                .split_whitespace()
                .next()
                .unwrap()
                .to_lowercase();
            assert!(
                q.query.to_lowercase().contains(&city) && !doc.text.to_lowercase().contains(&city)
            );
        }
        if q.kind == "concept" {
            let body = format!("{} {} {}", doc.text, doc.source, doc.tags.join(" "));
            let terms: HashSet<_> = tokens(&body).into_iter().collect();
            assert!(
                tokens(&q.query).iter().all(|t| !terms.contains(t)),
                "token overlap: {}",
                q.query
            );
            let full = body.to_lowercase();
            let words: HashSet<_> = full.split(|c: char| !c.is_alphanumeric()).collect();
            assert!(
                q.query
                    .to_lowercase()
                    .split_whitespace()
                    .all(|t| !words.contains(t)),
                "word overlap: {}",
                q.query
            );
        }
    }
    let n = docs.len();
    drop(docs);
    let start = Instant::now();
    let store = Store::open(&root, true)?;
    let build = ms(start);
    let ix = store.index();
    let mut hybrid = evaluate(&qs, &ids, |q| {
        ix.search(q, &Options::default(), true)
            .into_iter()
            .map(|x| x.0)
            .collect()
    });
    hybrid["build_ms"] = json!(build);
    hybrid["svd_rank"] = json!(ix.rank());
    drop(store);
    let start = Instant::now();
    let bm = Index::build(read_corpus(&root)?, false);
    let build = ms(start);
    let mut lexical_result = evaluate(&qs, &ids, |q| lexical(&bm, q));
    lexical_result["build_ms"] = json!(build);
    drop(bm);
    let start = Instant::now();
    let docs = read_corpus(&root)?;
    let scan = Grep::new(&docs);
    let build = ms(start);
    let mut grep = evaluate(&qs, &ids, |q| scan.search(q, 10));
    grep["build_ms"] = json!(build);
    let result = json!({"memories":n,"queries":qs.len(),"timed_repetitions":7,"memka":hybrid,"bm25":lexical_result,"substring":grep});
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
