// Packing density of the after-call per-track step on recordings read in place: durations and
// window counts only.
use fofoca_core::audio;
fn main() {
    let root = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let (mut tot_audio, mut tot_speech, mut tot_win, mut tot_win_audio) = (0.0, 0.0, 0usize, 0.0);
    let mut n = 0;
    for e in std::fs::read_dir(&root).unwrap().flatten() {
        let mut line = String::new();
        let mut any = false;
        for f in ["mic.wav", "system.wav"] {
            let p = e.path().join(f);
            if !p.is_file() { continue; }
            let s = audio::read_wav(&p).unwrap();
            let secs = s.len() as f64 / 16000.0;
            let spans = audio::speech_spans(&s, &Default::default());
            let speech: f64 = spans.iter().map(|x| (x.end - x.start) as f64 / 16000.0).sum();
            let wins = audio::pack(&spans, &s, 30., 1.);
            let wa: f64 = wins.iter().map(|w| w.audio.len() as f64 / 16000.0).sum();
            line += &format!("  {f:10} {secs:6.0}s audio, {speech:6.0}s speech, {:3} windows, mean window {:4.1}s", wins.len(), wa / wins.len().max(1) as f64);
            tot_audio += secs; tot_speech += speech; tot_win += wins.len(); tot_win_audio += wa; any = true;
        }
        if any { n += 1; println!("meeting {n}:{line}"); }
    }
    println!("TOTAL {n} meetings: {tot_audio:.0}s track audio, {tot_speech:.0}s speech ({:.0}%), {tot_win} windows, mean window {:.1}s of 30", 100.0 * tot_speech / tot_audio, tot_win_audio / tot_win as f64);
}
