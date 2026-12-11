#[allow(dead_code)]
mod baseline;
use memka::{Result, store::read_corpus};
use std::path::Path;
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: grep DIRECTORY QUERY".into());
    }
    let docs = read_corpus(Path::new(&args[1]))?;
    for i in baseline::Grep::new(&docs).search(&args[2], 10) {
        println!("{}\t{}", docs[i].id, docs[i].text);
    }
    Ok(())
}
