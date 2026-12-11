//! Putting speaker turns (spec 003) onto the transcript.
//!
//! `Call` segments are always re-attributed, to `s1`, `s2`, …. The mic track says it's **you**,
//! unless the meeting separates the mic too (spec 025): then its segments are split the same way,
//! into `m1`, `m2`, …. Each word takes the turn it overlaps most; a segment whose words change
//! speaker is split there. No voice is matched across the two tracks.

use std::collections::BTreeMap;

use crate::diarize::Turn;
use crate::model::{Segment, SpeakerInfo, Track, Word};

/// Speaker key for the local user (mic track).
pub const YOU: &str = "you";
/// Key prefix of voices on the call track.
pub const CALL_PREFIX: &str = "s";
/// Key prefix of voices on the mic track (spec 025).
pub const MIC_PREFIX: &str = "m";

/// Key of call voice `n`: `s{n}`.
pub fn key(speaker: u32) -> String {
    format!("{CALL_PREFIX}{speaker}")
}

/// Key of mic voice `n`: `m{n}`.
pub fn mic_key(speaker: u32) -> String {
    format!("{MIC_PREFIX}{speaker}")
}

/// Fewer words than this are folded into the neighbouring piece instead of becoming their own line.
const MIN_PIECE_WORDS: usize = 2;

/// Put the turns on the transcript: `call` on the Call lines, `mic` on the You lines. With
/// `mic = None` every You line stays [`YOU`].
pub fn assign(segments: &[Segment], call: &[Turn], mic: Option<&[Turn]>) -> Vec<Segment> {
    let mut out = Vec::with_capacity(segments.len());
    for seg in segments {
        match (seg.track, mic) {
            (Track::You, None) => out.push(Segment { speaker: Some(YOU.into()), ..seg.clone() }),
            (Track::You, Some(turns)) => split(seg, turns, mic_key, &mut out),
            (Track::Call, _) => split(seg, call, key, &mut out),
        }
    }
    // Splitting a line can put its later pieces after lines of the other track that start earlier
    // (overlapping speech). Replay and export expect start order; the sort is stable, so lines that
    // start together keep their order.
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Label one segment's words with `turns`, splitting it where the speaker changes.
fn split(seg: &Segment, turns: &[Turn], key: fn(u32) -> String, out: &mut Vec<Segment>) {
    if seg.words.is_empty() {
        out.push(Segment { speaker: best_turn(turns, seg.start, seg.end).map(key), ..seg.clone() });
        return;
    }
    let mut labels: Vec<Option<u32>> = seg.words.iter().map(|w| best_turn(turns, w.start, w.end)).collect();
    fill_gaps(&mut labels);
    for (speaker, words) in pieces(&seg.words, &labels) {
        out.push(Segment {
            start: words.first().map(|w| w.start).unwrap_or(seg.start),
            end: words.last().map(|w| w.end).unwrap_or(seg.end),
            // words carry Whisper's leading space (" dois")
            text: words.iter().map(|w| w.text.as_str()).collect::<String>().trim().to_string(),
            track: seg.track,
            words: words.to_vec(),
            speaker: speaker.map(key),
        });
    }
}

/// Turn with the largest overlap with `[a, b]`; if none overlaps, the closest one within 1 s.
fn best_turn(turns: &[Turn], a: f64, b: f64) -> Option<u32> {
    let overlap = |t: &Turn| (b.min(t.end) - a.max(t.start)).max(0.0);
    if let Some(t) = turns.iter().filter(|t| overlap(t) > 0.0).max_by(|x, y| overlap(x).total_cmp(&overlap(y))) {
        return Some(t.speaker);
    }
    let gap = |t: &Turn| if t.end < a { a - t.end } else { t.start - b };
    turns.iter().filter(|t| gap(t) <= 1.0).min_by(|x, y| gap(x).total_cmp(&gap(y))).map(|t| t.speaker)
}

/// Words with no turn take the previous word's speaker (or the next one's at the start).
fn fill_gaps(labels: &mut [Option<u32>]) {
    for i in 1..labels.len() {
        if labels[i].is_none() {
            labels[i] = labels[i - 1];
        }
    }
    for i in (0..labels.len().saturating_sub(1)).rev() {
        if labels[i].is_none() {
            labels[i] = labels[i + 1];
        }
    }
}

/// Consecutive words with the same speaker, with tiny pieces merged into a neighbour.
fn pieces<'a>(words: &'a [Word], labels: &[Option<u32>]) -> Vec<(Option<u32>, &'a [Word])> {
    let mut runs: Vec<(Option<u32>, usize, usize)> = Vec::new();
    for (i, l) in labels.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if r.0 == *l => r.2 = i + 1,
            _ => runs.push((*l, i, i + 1)),
        }
    }
    // merge short runs into the previous run (or the next, for the first one)
    let mut merged: Vec<(Option<u32>, usize, usize)> = Vec::new();
    for r in runs {
        match merged.last_mut() {
            Some(last) if r.2 - r.1 < MIN_PIECE_WORDS || last.0 == r.0 => last.2 = r.2,
            _ => merged.push(r),
        }
    }
    if merged.len() > 1 && merged[0].2 - merged[0].1 < MIN_PIECE_WORDS {
        let first = merged.remove(0);
        merged[0].1 = first.1;
    }
    merged.into_iter().map(|(l, a, b)| (l, &words[a..b])).collect()
}

/// Speakers present in the transcript, keeping names already given.
pub fn roster(segments: &[Segment], previous: &BTreeMap<String, SpeakerInfo>) -> BTreeMap<String, SpeakerInfo> {
    segments
        .iter()
        .filter_map(|s| s.speaker.clone())
        .filter(|k| k != YOU)
        .map(|k| {
            let info = previous.get(&k).cloned().unwrap_or_default();
            (k, info)
        })
        .collect()
}

/// Whether a speaker key is a voice on the mic track (`m1`, `m2`, …; spec 025).
pub fn is_mic_key(key: &str) -> bool {
    key.strip_prefix(MIC_PREFIX).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn key_number(key: &str, prefix: &str) -> Option<usize> {
    key.strip_prefix(prefix)?.parse().ok()
}

/// The `N` of "Person N" (spec 025). A call voice keeps its own number (`s3` is Person 3, as
/// before 025), so existing meetings, their notes and their exports read the same. Mic voices
/// come after the highest call voice in the meeting: with `s1`, `s3` and `m1`, `m2`, the mic
/// voices are Persons 4 and 5. A key not in `speakers` counts as if it were.
pub fn display_index(key: &str, speakers: &BTreeMap<String, SpeakerInfo>) -> usize {
    if let Some(n) = key_number(key, CALL_PREFIX) {
        return n.max(1);
    }
    match key_number(key, MIC_PREFIX) {
        Some(n) => speakers.keys().filter_map(|k| key_number(k, CALL_PREFIX)).max().unwrap_or(0) + n.max(1),
        None => 1,
    }
}

/// Display name for a segment's speaker: the given name, else "Person N" / "Pessoa N" (numbered
/// by [`display_index`]), else the track (You / Call).
pub fn display_name(seg: &Segment, speakers: &BTreeMap<String, SpeakerInfo>, language: &str) -> String {
    let pt = language == "pt";
    match seg.speaker.as_deref() {
        Some(YOU) => (if pt { "Você" } else { "You" }).into(),
        Some(k) => match speakers.get(k).and_then(|s| s.name.clone()) {
            Some(name) => name,
            None => format!("{} {}", if pt { "Pessoa" } else { "Person" }, display_index(k, speakers)),
        },
        None => match seg.track {
            Track::You => (if pt { "Você" } else { "You" }).into(),
            Track::Call => (if pt { "Chamada" } else { "Call" }).into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whisper::approx_words;

    fn seg(start: f64, end: f64, text: &str, track: Track) -> Segment {
        Segment { start, end, text: text.into(), track, words: approx_words(start, end, text), speaker: None }
    }

    #[test]
    fn splits_a_call_segment_where_the_speaker_changes() {
        // 8 words over 0–8 s; speaker 1 until 4 s, speaker 2 after
        let s = seg(0.0, 8.0, "um dois três quatro cinco seis sete oito", Track::Call);
        let turns = [Turn { start: 0.0, end: 4.0, speaker: 1 }, Turn { start: 4.0, end: 8.0, speaker: 2 }];
        let out = assign(&[s], &turns, None);
        assert_eq!(out.len(), 2, "{out:#?}");
        assert_eq!(out[0].speaker.as_deref(), Some("s1"));
        assert_eq!(out[1].speaker.as_deref(), Some("s2"));
        assert_eq!(format!("{} {}", out[0].text, out[1].text), "um dois três quatro cinco seis sete oito");
        assert!(out[0].end <= out[1].start);
    }

    #[test]
    fn mic_lines_stay_yours_and_blips_dont_split() {
        let you = seg(0.0, 2.0, "oi gente", Track::You);
        // a one-word blip of speaker 2 inside speaker 1's line
        let call = seg(2.0, 7.0, "então vamos falar do relatório", Track::Call);
        let turns = [Turn { start: 2.0, end: 4.0, speaker: 1 }, Turn { start: 4.0, end: 4.9, speaker: 2 }, Turn { start: 4.9, end: 7.0, speaker: 1 }];
        let out = assign(&[you, call], &turns, None);
        assert_eq!(out.len(), 2, "{out:#?}");
        assert_eq!(out[0].speaker.as_deref(), Some(YOU));
        assert_eq!(out[1].speaker.as_deref(), Some("s1"));
    }

    #[test]
    fn split_pieces_stay_in_time_order_with_overlapping_tracks() {
        // a mic line over 0–8 s split at 4 s, and a call line starting at 2 s during it
        let you = seg(0.0, 8.0, "um dois três quatro cinco seis sete oito", Track::You);
        let call = seg(2.0, 3.0, "sim", Track::Call);
        let mic = [Turn { start: 0.0, end: 4.0, speaker: 1 }, Turn { start: 4.0, end: 8.0, speaker: 2 }];
        let call_turns = [Turn { start: 2.0, end: 3.0, speaker: 1 }];
        let out = assign(&[you, call], &call_turns, Some(&mic));
        let starts: Vec<f64> = out.iter().map(|s| s.start).collect();
        assert!(starts.windows(2).all(|w| w[0] <= w[1]), "out of order: {starts:?}");
        let who: Vec<_> = out.iter().map(|s| s.speaker.as_deref().unwrap()).collect();
        assert_eq!(who, ["m1", "s1", "m2"]);
    }

    #[test]
    fn words_outside_any_turn_follow_their_neighbours() {
        let call = seg(10.0, 14.0, "a b c d", Track::Call);
        let turns = [Turn { start: 11.0, end: 13.0, speaker: 3 }];
        let out = assign(&[call], &turns, None);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].speaker.as_deref(), Some("s3"));
        // nothing near: no speaker
        let far = seg(50.0, 52.0, "x y", Track::Call);
        assert_eq!(assign(&[far], &turns, None)[0].speaker, None);
    }

    #[test]
    fn roster_keeps_names_and_display_falls_back() {
        let mut segs = assign(&[seg(0.0, 4.0, "a b c d", Track::Call)], &[Turn { start: 0.0, end: 4.0, speaker: 2 }], None);
        segs.push(seg(5.0, 6.0, "eu", Track::You));
        let mut prev = BTreeMap::new();
        prev.insert("s2".to_string(), SpeakerInfo { name: Some("Fernanda".into()) });
        prev.insert("s9".to_string(), SpeakerInfo { name: Some("gone".into()) });
        let r = roster(&segs, &prev);
        assert_eq!(r.keys().collect::<Vec<_>>(), vec!["s2"]);
        assert_eq!(display_name(&segs[0], &r, "pt"), "Fernanda");
        // a call voice keeps its own number, even when it's the only one left (spec 025)
        assert_eq!(display_name(&segs[0], &BTreeMap::new(), "pt"), "Pessoa 2");
        assert_eq!(display_name(&segs[1], &r, "en"), "You");
    }

    fn unnamed(keys: &[&str]) -> BTreeMap<String, SpeakerInfo> {
        keys.iter().map(|k| (k.to_string(), SpeakerInfo::default())).collect()
    }

    #[test]
    fn separated_mic_lines_get_m_keys_and_call_lines_s_keys() {
        let you = seg(0.0, 8.0, "um dois três quatro cinco seis sete oito", Track::You);
        let call = seg(10.0, 14.0, "a b c d", Track::Call);
        let mic_turns = [Turn { start: 0.0, end: 4.0, speaker: 1 }, Turn { start: 4.0, end: 8.0, speaker: 2 }];
        let call_turns = [Turn { start: 10.0, end: 14.0, speaker: 1 }];
        let out = assign(&[you, call], &call_turns, Some(&mic_turns));
        let keys: Vec<_> = out.iter().map(|s| s.speaker.as_deref()).collect();
        assert_eq!(keys, vec![Some("m1"), Some("m2"), Some("s1")], "{out:#?}");
        assert!(out[..2].iter().all(|s| s.track == Track::You));
        assert!(!out.iter().any(|s| s.speaker.as_deref() == Some(YOU)));
        let r = roster(&out, &BTreeMap::new());
        assert_eq!(r.keys().collect::<Vec<_>>(), vec!["m1", "m2", "s1"]);
    }

    #[test]
    fn mic_lines_with_no_mic_voice_nearby_have_no_speaker() {
        let you = seg(30.0, 32.0, "x y", Track::You);
        let out = assign(&[you], &[], Some(&[Turn { start: 0.0, end: 2.0, speaker: 1 }]));
        assert_eq!(out[0].speaker, None);
        assert_eq!(display_name(&out[0], &BTreeMap::new(), "en"), "You");
    }

    #[test]
    fn display_index_keeps_call_numbers_and_puts_mic_voices_after_the_highest() {
        let both = unnamed(&["m1", "s1", "s2"]);
        assert_eq!(["s1", "s2", "m1"].map(|k| display_index(k, &both)), [1, 2, 3]);
        let room = unnamed(&["m1", "m2"]);
        assert_eq!(["m1", "m2"].map(|k| display_index(k, &room)), [1, 2]);
        // a call voice keeps its number when others were folded away (as before spec 025),
        // so notes and exports written earlier still match the transcript
        let gaps = unnamed(&["s2", "s3"]);
        assert_eq!(["s2", "s3"].map(|k| display_index(k, &gaps)), [2, 3]);
        // by key number, not by the map's string order (s10 sorts before s2 as text)
        let many = unnamed(&["s10", "s2", "m3", "m11"]);
        assert_eq!(["s2", "s10", "m3", "m11"].map(|k| display_index(k, &many)), [2, 10, 13, 21]);
        // no two voices share a number
        let mixed = unnamed(&["s1", "s3", "m1", "m2"]);
        assert_eq!(["s1", "s3", "m1", "m2"].map(|k| display_index(k, &mixed)), [1, 3, 4, 5]);
        assert!(is_mic_key("m2") && !is_mic_key("s2") && !is_mic_key("you") && !is_mic_key("m"));
        let mut named = both.clone();
        named.insert("s1".into(), SpeakerInfo { name: Some("Ana".into()) });
        let m1 = Segment { speaker: Some("m1".into()), ..seg(0.0, 1.0, "oi", Track::You) };
        assert_eq!(display_name(&m1, &named, "en"), "Person 3");
        assert_eq!(display_name(&m1, &named, "pt"), "Pessoa 3");
    }

    #[test]
    fn turning_the_mic_off_drops_mic_names_and_on_keeps_call_names() {
        let lines = [seg(0.0, 4.0, "a b c d", Track::You), seg(5.0, 9.0, "e f g h", Track::Call)];
        let call = [Turn { start: 5.0, end: 9.0, speaker: 1 }];
        let mic = [Turn { start: 0.0, end: 4.0, speaker: 1 }];
        let named = |k: &str, n: &str| (k.to_string(), SpeakerInfo { name: Some(n.into()) });
        // on, with the call voice already named: the call name stays, the mic voice is new
        let only_call: BTreeMap<_, _> = [named("s1", "Bruno")].into();
        let on = roster(&assign(&lines, &call, Some(&mic)), &only_call);
        assert_eq!(on.keys().collect::<Vec<_>>(), vec!["m1", "s1"]);
        assert_eq!(on["s1"].name.as_deref(), Some("Bruno"));
        assert_eq!(on["m1"].name, None);
        // on again after naming the mic voice: both names kept
        let both: BTreeMap<_, _> = [named("s1", "Bruno"), named("m1", "Carla")].into();
        assert_eq!(roster(&assign(&lines, &call, Some(&mic)), &both), both);
        // off: the mic voice and its name are gone, the call name stays, mic lines are You again
        let off_segs = assign(&lines, &call, None);
        let off = roster(&off_segs, &both);
        assert_eq!(off.keys().collect::<Vec<_>>(), vec!["s1"]);
        assert_eq!(off["s1"].name.as_deref(), Some("Bruno"));
        assert_eq!(off_segs[0].speaker.as_deref(), Some(YOU));
    }
}
