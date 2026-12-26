// Times what the Tauri commands that run on the main thread do, against a meetings folder read in
// place. Prints timings, counts and sizes only — never content.
use fofoca_core::Store;
use std::time::Instant;
fn t<T>(reps: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let mut v = Vec::new(); let mut last = None;
    for _ in 0..reps { let s = Instant::now(); last = Some(f()); v.push(s.elapsed().as_secs_f64() * 1e3); }
    v.sort_by(f64::total_cmp); (v[v.len() / 2], last.unwrap())
}
fn main() {
    let root = std::env::args().nth(1).expect("meetings dir");
    let store = Store::new(&root).unwrap();
    let (ms, list) = t(15, || store.list(None).unwrap());
    println!("list_meetings      {ms:7.2} ms  ({} meetings, {} B json)", list.len(), serde_json::to_vec(&list).unwrap().len());
    let (ms, _) = t(15, || store.known_labels().unwrap());
    println!("known_labels       {ms:7.2} ms");
    let (ms, tasks) = t(15, || store.tasks().unwrap());
    println!("list_tasks         {ms:7.2} ms  ({} tasks)", tasks.len());
    let (ms, _) = t(15, || list.iter().map(|m| fofoca_core::retention::audio_bytes(&store, &m.id)).sum::<u64>());
    println!("storage (after list) {ms:5.2} ms");
    // the biggest meeting by line count
    let big = list.iter().max_by_key(|m| std::fs::metadata(store.dir(&m.id).join("transcript.jsonl")).map(|x| x.len()).unwrap_or(0)).unwrap();
    let (ms, m) = t(9, || store.load(&big.id).unwrap());
    println!("get_meeting load   {ms:7.2} ms  ({} lines)", m.segments.len());
    let (ms, bytes) = t(9, || serde_json::to_vec(&m).unwrap());
    println!("  + serialize      {ms:7.2} ms  ({:.2} MB json)", bytes.len() as f64 / 1e6);
    let words: usize = m.segments.iter().map(|s| s.words.len()).sum();
    let no_words: Vec<_> = m.segments.iter().map(|s| { let mut s = s.clone(); s.words.clear(); s }).collect();
    println!("  words objects    {words}; json without words {:.2} MB", serde_json::to_vec(&no_words).unwrap().len() as f64 / 1e6);
}
