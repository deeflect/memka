use memka::{Result, search::Options, store::Store};
use serde_json::json;
use std::{collections::BTreeSet, hint::black_box, path::Path, time::Instant};

fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}
fn main() -> Result<()> {
    let arg = std::env::args().nth(1).ok_or("vault COPY_OF_VAULT")?;
    let root = Path::new(&arg);
    let started = Instant::now();
    let store = Store::open(root, true)?;
    let build = started.elapsed().as_secs_f64() * 1000.;
    let ix = store.index();
    let c = &ix.catalog;
    let mut search = vec![];
    let mut hint = vec![];
    let queries = [
        "Relay Bot",
        "Bramble power markets",
        "Vesper design canvas",
        "Foundry Lab animation",
        "Harbor project workflow",
    ];
    for pass in 0..32 {
        for query in queries {
            let now = Instant::now();
            black_box(ix.search(query, &Options::default(), true));
            let s = now.elapsed();
            let now = Instant::now();
            let text = black_box(ix.hint(query, Some(Path::new("/work/vesper")), 600));
            let h = now.elapsed();
            assert!(!text.is_empty() && text.len() <= 600);
            if pass > 0 {
                search.push(s.as_secs_f64() * 1000.);
                hint.push(h.as_secs_f64() * 1000.);
            }
        }
    }
    let mut wiki = BTreeSet::new();
    for (i, n) in c.notes.iter().enumerate() {
        for link in n.links.iter().filter(|l| !l.relative) {
            if let Some(j) = c.link_target(n, link) {
                wiki.insert((i, j, &link.kind));
            }
        }
    }
    println!(
        "{}",
        json!({"notes":c.notes.len(),"observations":c.notes.iter().map(|n|n.observations.len()).sum::<usize>(),
        "resolved_wikilink_edges":wiki.len(),"resolved_edges":c.edges.iter().map(Vec::len).sum::<usize>(),
        "projects_inferred_notes":c.notes.iter().filter(|n|n.inferred).count(),"cold_index_ms":build,
        "index_bytes":root.join(".memka/index.bin").metadata()?.len(),"warm_search_p50_ms":median(&mut search),
        "warm_hint_p50_ms":median(&mut hint),"timed_samples":search.len(),"queries":queries})
    );
    Ok(())
}
