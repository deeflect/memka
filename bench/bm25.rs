use memka::{
    Result,
    search::{Index, Options},
    store::read_corpus,
};
use std::path::Path;
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: bm25 DIRECTORY QUERY".into());
    }
    let ix = Index::build(read_corpus(Path::new(&args[1]))?, false);
    println!(
        "{}",
        serde_json::to_string(&ix.hits(&ix.search(&args[2], &Options::default(), false), 800))?
    );
    Ok(())
}
