//! Learning from the user's own corrections (自動學詞).
//!
//! Two ways in, one store of corrections (`yuyin_learned.json`):
//!
//! - **Watched** ([`after_paste`]): after Moqi pastes, the field it typed
//!   into is read now and then (the same `session::focused_field` as the
//!   field probe) until the user is done with it. Apps that hide their
//!   fields until asked (VS Code, Slack…) are asked at the key press
//!   (`session::wake_accessibility`).
//! - **Taught** ([`teach`]): the user corrects a dictation in Moqi's history.
//!   It works the same in every app on every platform, because nothing is
//!   read from other apps.
//!
//! Either way, a correction is learned at once when it fixes a misheard
//! word: one turned into an English term (蘇帕貝斯 → Supabase), or a Chinese
//! word that sounds alike (實做 → 實作, 時辰 → 時程; [`sounds_alike`]). A
//! correction that changes the sound (但是 → 可是) is a rewording, not a
//! misheard word: applied everywhere it would replace every 但是 the user
//! ever says, so it is learned only once the user has made it twice.
//!
//! A learned correction is applied to later dictations, before and after the
//! clean-up. Its corrected word also joins the dictionary, which the
//! clean-up spells by and the recognizer listens for (`asr_vocab`), so the
//! word comes out right however it would have been misheard next time.
//!
//! Privacy (docs/隱私.md): watching is off until the user turns it on
//! (`YuyinConfig::learn_from_edits`); the field's text is compared in memory
//! and dropped; only the corrected words are saved; nothing is sent
//! anywhere; password boxes are never read.

use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use log::{debug, warn};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager};

use super::config;
use super::context::FrontApp;
use super::session;

const FILE: &str = "yuyin_learned.json";
const FIRST_LOOK: Duration = Duration::from_millis(1200);
/// How often the field is read. A chat box empties when the user sends, and
/// the last reading before that is the corrected text: at 1 s a fix made
/// just before pressing Enter was often missed.
const EVERY: Duration = Duration::from_millis(500);
/// The paste must show up in the field this soon, or there is nothing to watch.
const SHOWS_WITHIN: Duration = Duration::from_secs(5);
/// Done once the text has stopped changing for this long after an edit.
const SETTLED: Duration = Duration::from_secs(6);
/// Nothing changed this long after the paste: nothing to learn.
const UNTOUCHED: Duration = Duration::from_secs(45);
const LONGEST: Duration = Duration::from_secs(180);
/// Focus is gone after this many unreadable looks in a row.
const MAX_MISSES: u32 = 6;
/// A rewording made this many times is applied from then on (a misheard
/// word needs one; see the module docs).
pub const TIMES_TO_LEARN: u32 = 2;

/// One correction the user made: `from` (what Moqi typed) → `to`.
#[derive(Clone, Debug, Serialize, Deserialize, Type, PartialEq)]
pub struct Rule {
    pub from: String,
    pub to: String,
    /// How many times the user made this correction.
    pub count: u32,
    /// Applied to new dictations.
    pub active: bool,
    /// Removed or undone by the user: kept so it is never learned again.
    pub dismissed: bool,
    /// When it was last seen, Unix milliseconds.
    pub last_seen: f64,
    /// When it last changed in any way (sync keeps the newest), Unix ms.
    #[serde(default)]
    pub changed: f64,
}

/// Bumped when the store needs a one-time update on loading.
/// 2 (2026-10-08): an English term must sound like what was typed for it;
/// rules learned under looser criteria are checked again (see [`recheck`]).
/// 3 (2026-10-08): which dictionary words learning added is recorded; for
/// the words from before, it is inferred (see [`infer_learned_words`]).
/// 4 (2026-10-09): punctuation at the ends of a change is not learned; rules
/// learned with it are turned off (see [`punctuated_off`]).
/// 5 (2026-10-09): a common word needs correcting twice (see
/// [`common_word`]); rules learned from one are checked again.
/// 6 (2026-12-31): the common words now include the ones people in Taiwan
/// say (影片) and numbers (第三批, 一次); rules learned from one are checked
/// again.
const CRITERIA: u32 = 6;

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    rules: Vec<Rule>,
    /// The [`CRITERIA`] the store was last updated to.
    #[serde(default)]
    criteria: u32,
    /// Dictionary words that learning added, not the user. Only these ever
    /// leave the dictionary on their own (see [`tidy`]).
    #[serde(default)]
    words: Vec<String>,
}

static STORE: Lazy<RwLock<Option<Store>>> = Lazy::new(|| RwLock::new(None));

fn store_path(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok().map(|d| d.join(FILE))
}

/// Run `f` on the store (loaded on first use), saving it if `f` says so.
fn with_store<T>(app: &AppHandle, f: impl FnOnce(&mut Store) -> (T, bool)) -> T {
    let mut slot = STORE.write().unwrap_or_else(|e| e.into_inner());
    let store = slot.get_or_insert_with(|| {
        store_path(app)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    });
    let rechecked = store.criteria < CRITERIA;
    if store.criteria < 2 {
        let off = recheck(store, now_ms());
        if off > 0 {
            debug!("learn: {off} correction(s) learned under looser criteria are off now");
        }
    }
    if store.criteria < 3 {
        store.words = infer_learned_words(&config::get(app).vocab, &store.rules);
    }
    if store.criteria < 4 {
        let off = punctuated_off(store, now_ms());
        if off > 0 {
            debug!("learn: {off} correction(s) learned with punctuation are off now");
        }
    }
    if store.criteria < 6 {
        let off = common_off(store, now_ms());
        if off > 0 {
            debug!("learn: {off} correction(s) of common words are off now");
        }
    }
    store.criteria = CRITERIA;
    let (result, changed) = f(store);
    if changed || rechecked {
        if let Some(path) = store_path(app) {
            let written = serde_json::to_string_pretty(&*store)
                .map_err(|e| e.to_string())
                .and_then(|json| std::fs::write(&path, json).map_err(|e| e.to_string()));
            if let Err(e) = written {
                warn!("Failed to save learned corrections: {e}");
            }
        }
    }
    result
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------- applying

/// `text` with every learned correction applied.
pub fn apply(app: &AppHandle, text: &str) -> String {
    let mut rules: Vec<(String, String)> = with_store(app, |s| {
        let active = s
            .rules
            .iter()
            .filter(|r| r.active && !r.dismissed)
            .map(|r| (r.from.clone(), r.to.clone()))
            .collect();
        (active, false)
    });
    if rules.is_empty() {
        return text.to_string();
    }
    // Longer first, so 蘇帕貝斯 wins over 貝斯.
    rules.sort_by_key(|(from, _)| std::cmp::Reverse(from.chars().count()));
    let dictionary = config::get(app).vocab;
    correct(text, &rules, &dictionary)
}

/// `text` with `rules` applied, leaving alone the everyday words and the
/// dictionary's words they would cut into.
fn correct(text: &str, rules: &[(String, String)], dictionary: &[String]) -> String {
    apply_by_sound(&apply_rules(text, rules, dictionary), rules, dictionary)
}

/// The longest everyday word in the common-word lists, in characters.
const LONGEST_COMMON: usize = 4;

/// Whether replacing `chars[at..at + len]` would cut into an everyday word or
/// a dictionary word: one that reaches past either end of it. Chinese has no
/// spaces, so 過客 (→ grok) is also in 通過客戶, and what sounds like it in
/// 如果可以. A word wholly inside the spot is no reason to leave it (他們也 →
/// timing), nor, unless `whole`, is the spot itself.
fn cuts_a_word(
    chars: &[char],
    at: usize,
    len: usize,
    dictionary: &[Vec<char>],
    whole: bool,
) -> bool {
    let end = at + len;
    let reaches_out = |start: usize, stop: usize| {
        start < end
            && stop > at
            && (start < at || stop > end || (whole && (start, stop) == (at, end)))
    };
    let longest = dictionary
        .iter()
        .map(Vec::len)
        .fold(LONGEST_COMMON, usize::max);
    for start in at.saturating_sub(longest - 1)..end {
        for stop in (start + 2)..=(start + LONGEST_COMMON).min(chars.len()) {
            if reaches_out(start, stop) && chars[start..stop].iter().all(|&c| is_han(c)) {
                let word: String = chars[start..stop].iter().collect();
                if common_word(&word) {
                    return true;
                }
            }
        }
        if dictionary
            .iter()
            .any(|w| reaches_out(start, start + w.len()) && chars[start..].starts_with(w))
        {
            return true;
        }
    }
    false
}

/// The dictionary's Chinese words, as characters (see [`cuts_a_word`]).
fn chinese_words(dictionary: &[String]) -> Vec<Vec<char>> {
    dictionary
        .iter()
        .map(|w| w.trim().chars().collect::<Vec<char>>())
        .filter(|w| w.len() >= 2 && w.iter().all(|&c| is_han(c)))
        .collect()
}

/// The recognizer spells an English name it doesn't know with whatever
/// characters sound like it, and not the same ones each time: taught
/// 深拓 -> Zentro, it wrote 申拓 the next time. So a correction to an English
/// term also replaces any Chinese spelling that sounds like the one taught
/// (two characters or more). Corrections between Chinese words stay exact:
/// a word that sounds like 時辰 may well be meant.
///
/// Only each character's usual reading counts: 需 can also be read nuo, and
/// matching any reading turned 我們需要 into 我 mona 要 for someone who had
/// taught 夢娜 -> mona. Everyday words are left whole (see [`cuts_a_word`]).
fn apply_by_sound(text: &str, rules: &[(String, String)], dictionary: &[String]) -> String {
    let by_sound: Vec<(Vec<String>, &str)> = rules
        .iter()
        .filter(|(from, to)| {
            is_english(to) && from.chars().count() >= 2 && from.chars().all(is_han)
        })
        .filter_map(|(from, to)| {
            let usual: Option<Vec<String>> = from.chars().map(usual_reading).collect();
            usual.map(|s| (s, to.as_str()))
        })
        .collect();
    if by_sound.is_empty() {
        return text.to_string();
    }
    let dictionary = chinese_words(dictionary);
    let chars: Vec<char> = text.chars().collect();
    let readings: Vec<Option<String>> = chars.iter().map(|&c| usual_reading(c)).collect();
    let sounds_like = |at: usize, syllables: &[String]| {
        at + syllables.len() <= chars.len()
            && syllables
                .iter()
                .enumerate()
                .all(|(k, want)| readings[at + k].as_ref() == Some(want))
            && !cuts_a_word(&chars, at, syllables.len(), &dictionary, true)
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        match by_sound.iter().find(|(syl, _)| sounds_like(i, syl)) {
            Some((syl, to)) => {
                out.push_str(&spaced(
                    out.chars().next_back(),
                    to,
                    chars.get(i + syl.len()).copied(),
                ));
                i += syl.len();
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// `to` with a space on a side where English meets Chinese, the way Moqi
/// writes mixed text (交給 Kalopp 團隊, not 交給Kalopp團隊).
fn spaced(before: Option<char>, to: &str, after: Option<char>) -> String {
    let latin = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    let lead = before.is_some_and(is_han) && latin(to.chars().next());
    let trail = after.is_some_and(is_han) && latin(to.chars().next_back());
    format!(
        "{}{to}{}",
        if lead { " " } else { "" },
        if trail { " " } else { "" }
    )
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}

fn apply_rules(text: &str, rules: &[(String, String)], dictionary: &[String]) -> String {
    let chinese = chinese_words(dictionary);
    rules.iter().fold(text.to_string(), |text, (from, to)| {
        // Longer terms that contain `from`: Code -> Kodi must not touch the
        // Code of Claude Code, whether that is a dictionary term or what
        // another correction just wrote.
        let terms: Vec<&str> = dictionary
            .iter()
            .chain(rules.iter().map(|(_, written)| written))
            .map(|w| w.trim())
            .filter(|w| w.len() > from.len() && find_ignoring_case(w, from, 0).is_some())
            .collect();
        replace_whole(&text, from, to, &terms, &chinese)
    })
}

/// Like `str::find` from byte `start`, ignoring the case of ASCII letters.
fn find_ignoring_case(text: &str, what: &str, start: usize) -> Option<usize> {
    let (text, what) = (text.as_bytes(), what.as_bytes());
    if what.is_empty() || text.len() < what.len() {
        return None;
    }
    (start..=text.len() - what.len()).find(|&i| text[i..i + what.len()].eq_ignore_ascii_case(what))
}

/// Whether two characters belong to one Latin word.
fn glued(a: Option<char>, b: Option<char>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric())
}

/// Where `what` is in `text` as whole words, ignoring case.
fn whole_spans(text: &str, what: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut search = 0;
    while let Some(at) = find_ignoring_case(text, what, search) {
        let end = at + what.len();
        if !glued(text[..at].chars().next_back(), what.chars().next())
            && !glued(what.chars().next_back(), text[end..].chars().next())
        {
            spans.push((at, end));
        }
        search = end;
    }
    spans
}

/// Ordinary words that product names end in (Google Cloud, Visual Studio Code).
const NAME_WORDS: &[&str] = &[
    "air", "app", "book", "chat", "cloud", "code", "drive", "flow", "hub", "lab", "mail", "make",
    "map", "maps", "max", "mini", "music", "note", "notes", "pay", "play", "plus", "pro", "search",
    "store", "studio", "web", "work",
];

/// Whether `word`, right after `before`, ends a longer English name: an
/// ordinary word, capitalized like the word it follows. Cloud -> Claude is
/// right on its own and wrong in Google Cloud.
fn ends_a_name(before: &str, word: &str) -> bool {
    let capital = |w: &str| w.starts_with(|c: char| c.is_ascii_uppercase());
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    let start = before
        .rfind(|c: char| !c.is_ascii_alphanumeric())
        .map_or(0, |i| {
            i + before[i..].chars().next().map_or(1, char::len_utf8)
        });
    capital(word)
        && capital(&before[start..])
        && NAME_WORDS.iter().any(|w| w.eq_ignore_ascii_case(word))
}

/// Replace `from` with `to`, but not inside a longer Latin word ("cloud" in
/// "cloudy"), and not where `to` is already written out (applying
/// Claude → Claude Code twice must not give "Claude Code Code"). Nor inside
/// one of the longer `terms`, nor where it would cut a Chinese word in two.
fn replace_whole(
    text: &str,
    from: &str,
    to: &str,
    terms: &[&str],
    chinese: &[Vec<char>],
) -> String {
    if from.is_empty() {
        return text.to_string();
    }
    if !text.contains(from) {
        return text.to_string();
    }
    let inner = to.find(from);
    let in_terms: Vec<(usize, usize)> = terms.iter().flat_map(|t| whole_spans(text, t)).collect();
    let is_chinese = from.chars().all(is_han);
    let chars: Vec<char> = if is_chinese {
        text.chars().collect()
    } else {
        Vec::new()
    };
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut search = 0;
    while let Some(pos) = text[search..].find(from) {
        let at = search + pos;
        let end = at + from.len();
        let written_out =
            inner.is_some_and(|k| at >= k && text.get(at - k..).is_some_and(|t| t.starts_with(to)));
        let inside_word = glued(text[..at].chars().next_back(), from.chars().next())
            || glued(from.chars().next_back(), text[end..].chars().next());
        let inside_term = in_terms.iter().any(|&(s, e)| s <= at && end <= e);
        let cuts = is_chinese
            && cuts_a_word(
                &chars,
                text[..at].chars().count(),
                from.chars().count(),
                chinese,
                false,
            );
        if !written_out && !inside_word && !inside_term && !cuts && !ends_a_name(&text[..at], from)
        {
            out.push_str(&text[last..at]);
            out.push_str(&spaced(
                text[..at].chars().next_back(),
                to,
                text[end..].chars().next(),
            ));
            last = end;
        }
        search = end;
    }
    out.push_str(&text[last..]);
    out
}

// ---------------------------------------------------------------- watching

/// Call right after a successful paste of `pasted` into `front`; `heard` is
/// the recognizer's text before the clean-up.
pub fn after_paste(app: &AppHandle, front: Option<FrontApp>, pasted: String, heard: String) {
    if config::get(app).learn_from_edits != Some(true) {
        return;
    }
    let Some(front) = front else { return };
    let pasted = normalize(&pasted);
    if pasted.trim().is_empty() {
        return;
    }
    let generation = session::generation();
    let app = app.clone();
    std::thread::spawn(move || {
        let Some(edited) = watch(front.pid, &pasted, generation) else {
            return;
        };
        let dictionary = config::get(&app).vocab;
        let heard = normalize(&heard);
        let (found, undone) = with_store(&app, |store| {
            let undone = undo_into(store, &pasted, &edited, now_ms());
            let found = learnable(&pasted, &heard, &edited, &dictionary, &store.rules, &undone);
            let changed = !undone.is_empty();
            ((found, undone), changed)
        });
        debug!(
            "learn: {} correction(s) in {}",
            found.len(),
            front.bundle_id
        );
        if found.is_empty() && undone.is_empty() {
            return;
        }
        let learned = record(&app, &found);
        if let Some((from, to)) = learned.first() {
            super::output::show_learned(&app, from, to, learned.len() - 1, generation);
        }
    });
}

/// Fields differ in line breaks (RichEdit uses \r) and non-breaking spaces.
fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\u{a0}', " ")
}

/// Read the field until the user is done with it; what became of the paste.
fn watch(pid: i32, pasted: &str, generation: u64) -> Option<String> {
    std::thread::sleep(FIRST_LOOK);
    let started = Instant::now();
    // The field when it first showed the paste, and its latest reading
    // that still has the text around the paste untouched.
    let mut baseline: Option<String> = None;
    let mut latest: Option<String> = None;
    let mut changed_at: Option<Instant> = None;
    let mut misses = 0;
    loop {
        // A new dictation takes over the field.
        if session::generation() != generation {
            break;
        }
        let reading = session::focused_field(pid)
            .and_then(|(_, v)| v)
            .map(|v| normalize(&v));
        match (reading, &baseline) {
            (Some(value), None) => {
                misses = 0;
                if value.contains(pasted) {
                    latest = Some(value.clone());
                    baseline = Some(value);
                } else if started.elapsed() >= SHOWS_WITHIN {
                    return None;
                }
            }
            // Sent (a chat box empties): the last reading is the final text.
            (Some(value), Some(_)) if value.trim().is_empty() => break,
            (Some(value), Some(base))
                if edited_span(base, pasted, &value).is_some_and(|span| emptied(&span, pasted)) =>
            {
                break
            }
            (Some(value), Some(base)) if edited_span(base, pasted, &value).is_some() => {
                misses = 0;
                if latest.as_deref() != Some(value.as_str()) {
                    changed_at = Some(Instant::now());
                    latest = Some(value);
                }
            }
            // Unreadable, another field, or text outside the paste changed.
            _ => {
                misses += 1;
                if misses >= MAX_MISSES {
                    break;
                }
            }
        }
        let waited = started.elapsed();
        match changed_at {
            Some(at) if at.elapsed() >= SETTLED => break,
            None if waited >= UNTOUCHED => return None,
            _ => {}
        }
        if waited >= LONGEST {
            break;
        }
        std::thread::sleep(EVERY);
    }
    changed_at?;
    edited_span(baseline.as_deref()?, pasted, latest.as_deref()?)
}

/// The field was emptied (sent) rather than corrected: nothing of the paste
/// is left in its place, not one word. UI Automation reads an empty field
/// as its placeholder or label (VS Code's Claude Code input: "Ask Claude to
/// edit…"), so on Windows a sent chat box doesn't read as empty; taken for
/// the user's correction, a short dictation sent at once was learned as
/// 繼續。 → Ask Claude to edit…, and a fix made just before sending was lost.
fn emptied(span: &str, pasted: &str) -> bool {
    let words = |s: &str| -> Vec<String> {
        tokenize(s)
            .into_iter()
            .filter(|t| t.kind != Kind::Mark)
            .map(|t| s[t.start..t.end].to_lowercase())
            .collect()
    };
    let before = words(pasted);
    !words(span).iter().any(|w| before.contains(w))
}

/// What became of the paste: the part of `now` between the text that came
/// before and after it in `baseline`. None if that surrounding text changed.
fn edited_span(baseline: &str, pasted: &str, now: &str) -> Option<String> {
    let at = baseline.rfind(pasted)?;
    let (prefix, suffix) = (&baseline[..at], &baseline[at + pasted.len()..]);
    if now.len() < prefix.len() + suffix.len() || !now.starts_with(prefix) || !now.ends_with(suffix)
    {
        return None;
    }
    Some(now[prefix.len()..now.len() - suffix.len()].to_string())
}

// ---------------------------------------------------------------- comparing

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A run of ASCII letters and digits ("GitHub", "v2").
    Latin,
    /// One letter of any other script (Chinese characters one by one).
    Char,
    /// Punctuation and symbols.
    Mark,
}

#[derive(Debug)]
struct Tok {
    start: usize,
    end: usize,
    kind: Kind,
}

fn tokenize(s: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        if c.is_ascii_alphanumeric() {
            let mut end = i + c.len_utf8();
            while let Some(&(j, d)) = chars.peek() {
                if !d.is_ascii_alphanumeric() {
                    break;
                }
                end = j + d.len_utf8();
                chars.next();
            }
            out.push(Tok {
                start: i,
                end,
                kind: Kind::Latin,
            });
        } else {
            let kind = if c.is_alphanumeric() {
                Kind::Char
            } else {
                Kind::Mark
            };
            out.push(Tok {
                start: i,
                end: i + c.len_utf8(),
                kind,
            });
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Same(usize, usize),
    Del(usize),
    Ins(usize),
}

/// Longest-common-subsequence diff of two token lists.
fn diff(a: &[&str], b: &[&str]) -> Vec<Op> {
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[at(i, j)] = if a[i] == b[j] {
                lcs[at(i + 1, j + 1)] + 1
            } else {
                lcs[at(i + 1, j)].max(lcs[at(i, j + 1)])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut ops = Vec::with_capacity(n + m);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            ops.push(Op::Same(i, j));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[at(i, j + 1)] >= lcs[at(i + 1, j)]) {
            ops.push(Op::Ins(j));
            j += 1;
        } else {
            ops.push(Op::Del(i));
            i += 1;
        }
    }
    ops
}

/// Punctuation that ends or splits a sentence, never part of a term (unlike
/// the + of C++, the # of C# or the . of .NET).
fn sentence_mark(c: char) -> bool {
    "，。、！？：；…「」『』（）【】《》,;!?".contains(c)
}

/// Diffs bigger than this many token pairs are not worth comparing.
const MAX_CELLS: usize = 4_000_000;
/// Tokens on either side of one correction.
const MAX_TOKENS: usize = 6;

/// The word-level corrections from `pasted` to `edited`: (what Moqi typed,
/// what the user made of it). Rewrites, additions, deletions and changes to
/// punctuation alone are not corrections.
fn corrections(pasted: &str, edited: &str) -> Vec<(String, String)> {
    let (a, b) = (tokenize(pasted), tokenize(edited));
    if a.is_empty() || b.is_empty() || a.len() * b.len() > MAX_CELLS {
        return Vec::new();
    }
    let at: Vec<&str> = a.iter().map(|t| &pasted[t.start..t.end]).collect();
    let bt: Vec<&str> = b.iter().map(|t| &edited[t.start..t.end]).collect();
    let ops = diff(&at, &bt);
    // Rewritten rather than corrected: more than 40 % of it removed. Not for
    // a short dictation, where fixing one term is already that much
    // (打開蘇帕貝斯 -> 打開 Supabase); MAX_TOKENS still bounds each change.
    let removed = ops.iter().filter(|o| matches!(o, Op::Del(_))).count();
    if a.len() >= 10 && removed * 10 > a.len() * 4 {
        return Vec::new();
    }

    let mut found = Vec::new();
    let mut k = 0;
    while k < ops.len() {
        if matches!(ops[k], Op::Same(..)) {
            k += 1;
            continue;
        }
        let first = k;
        while k < ops.len() && !matches!(ops[k], Op::Same(..)) {
            k += 1;
        }
        let dels: Vec<usize> = ops[first..k]
            .iter()
            .filter_map(|o| if let Op::Del(i) = o { Some(*i) } else { None })
            .collect();
        let inss: Vec<usize> = ops[first..k]
            .iter()
            .filter_map(|o| if let Op::Ins(j) = o { Some(*j) } else { None })
            .collect();
        let before = first.checked_sub(1).map(|p| ops[p]);
        let after = ops.get(k).copied();
        if let Some(pair) = correction(pasted, edited, &a, &b, &dels, &inss, before, after) {
            if !found.contains(&pair) {
                found.push(pair);
            }
        }
    }
    found
}

#[allow(clippy::too_many_arguments)]
fn correction(
    pasted: &str,
    edited: &str,
    a: &[Tok],
    b: &[Tok],
    dels: &[usize],
    inss: &[usize],
    before: Option<Op>,
    after: Option<Op>,
) -> Option<(String, String)> {
    if dels.is_empty() || inss.is_empty() || dels.len() > MAX_TOKENS || inss.len() > MAX_TOKENS {
        return None;
    }
    let all_marks = |toks: &[Tok], idx: &[usize]| idx.iter().all(|&i| toks[i].kind == Kind::Mark);
    if all_marks(a, dels) || all_marks(b, inss) {
        return None;
    }
    // Sentence punctuation at either end belongs to the sentence, not the
    // word: a user who retyped "時間。" as "實踐" fixed 時間, and "時間。 →
    // 實踐" would eat the 。 wherever it applied. Past a trimmed mark, the
    // unchanged token is no longer the word's neighbour, so it can't widen a
    // lone character.
    let edges = |text: &str, toks: &[Tok], idx: &[usize]| {
        let mark = |i: &&usize| {
            text[toks[**i].start..toks[**i].end]
                .chars()
                .all(sentence_mark)
        };
        let lead = idx.iter().take_while(mark).count();
        (lead, idx.len() - idx.iter().rev().take_while(mark).count())
    };
    let (dels_from, dels_to) = edges(pasted, a, dels);
    let (inss_from, inss_to) = edges(edited, b, inss);
    let before = before.filter(|_| dels_from == 0 && inss_from == 0);
    let after = after.filter(|_| dels_to == dels.len() && inss_to == inss.len());
    let (dels, inss) = (&dels[dels_from..dels_to], &inss[inss_from..inss_to]);
    let (mut from_start, mut from_end) = (a[dels[0]].start, a[*dels.last()?].end);
    let (mut to_start, mut to_end) = (b[inss[0]].start, b[*inss.last()?].end);
    // One changed Chinese character is too small to apply on its own
    // (辰 → 程 would hit every 辰): take its neighbour too (時辰 → 時程).
    let one_char = |toks: &[Tok], idx: &[usize]| idx.len() == 1 && toks[idx[0]].kind == Kind::Char;
    if one_char(a, dels) || one_char(b, inss) {
        match (before, after) {
            (Some(Op::Same(i, j)), _) if a[i].kind == Kind::Char => {
                from_start = a[i].start;
                to_start = b[j].start;
            }
            (_, Some(Op::Same(i, j))) if a[i].kind == Kind::Char => {
                from_end = a[i].end;
                to_end = b[j].end;
            }
            _ => return None,
        }
    }
    let from = pasted[from_start..from_end].trim();
    let to = edited[to_start..to_end].trim();
    if from == to || from.chars().count() > 16 || to.chars().count() > 32 {
        return None;
    }
    Some((from.to_string(), to.to_string()))
}

// ---------------------------------------------------------------- remembering

/// Learn `found`; returns what applies from now on that didn't before.
fn record(app: &AppHandle, found: &[(String, String)]) -> Vec<(String, String)> {
    let learned = with_store(app, |store| {
        let learned = learn_into(store, found, now_ms(), false);
        (learned, true)
    });
    super::sync::changed();
    add_to_dictionary(app, &dictionary_words(&learned));
    // A correction changed back may have taken its word's reason away.
    tidy_dictionary(app);
    learned
}

/// The corrected words worth a dictionary entry: misheard terms only, so a
/// rewording (但是 → 可是) never crowds the recognizer's list.
fn dictionary_words(learned: &[(String, String)]) -> Vec<String> {
    learned
        .iter()
        .filter(|(from, to)| is_term(to) && misheard(from, to))
        .map(|(_, to)| to.clone())
        .collect()
}

/// What one taught correction learned, for the history page to show.
#[derive(Clone, Debug, Default, Serialize, Type, PartialEq)]
pub struct Taught {
    /// Corrections now applied to new dictations: (what Moqi typed, the fix).
    pub corrections: Vec<(String, String)>,
    /// Rewordings noted but not applied until the user makes them again.
    pub noted: Vec<(String, String)>,
    /// Words now in the dictionary (and listened for by the recognizer).
    pub words: Vec<String>,
    /// Corrections the user changed back, which no longer apply.
    pub undone: Vec<(String, String)>,
}

/// The user corrected `before` (what Moqi typed) into `after` in Moqi's
/// history: learn the misheard words at once, note the rewordings.
pub fn teach(app: &AppHandle, before: &str, heard: &str, after: &str) -> Taught {
    let dictionary = config::get(app).vocab;
    let (before, heard, after) = (normalize(before), normalize(heard), normalize(after));
    let (found, undone) = with_store(app, |store| {
        let undone = undo_into(store, &before, &after, now_ms());
        let found = learnable(&before, &heard, &after, &dictionary, &store.rules, &undone);
        let changed = !undone.is_empty();
        ((found, undone), changed)
    });
    if found.is_empty() {
        if !undone.is_empty() {
            super::sync::changed();
            tidy_dictionary(app);
        }
        return Taught {
            undone,
            ..Taught::default()
        };
    }
    let active = with_store(app, |store| {
        learn_into(store, &found, now_ms(), true);
        let active: Vec<(String, String)> = found
            .iter()
            .filter(|(from, to)| {
                store
                    .rules
                    .iter()
                    .any(|r| r.active && r.from == *from && r.to == *to)
            })
            .cloned()
            .collect();
        (active, true)
    });
    super::sync::changed();
    let words = dictionary_words(&active);
    add_to_dictionary(app, &words);
    tidy_dictionary(app);
    debug!(
        "learn: taught {} correction(s), {} applied now",
        found.len(),
        active.len()
    );
    Taught {
        noted: found.into_iter().filter(|f| !active.contains(f)).collect(),
        corrections: active,
        words,
        undone,
    }
}

/// The corrections to learn from the user turning `typed` into `edited`,
/// given what the recognizer `heard` before the clean-up.
///
/// A dictionary word is never learned as a mistake: the clean-up sometimes
/// "corrects" a name it doesn't know into one it does (卡洛普 came out as the
/// user's Claude), and learning Claude -> Kalopp from the user's fix would
/// replace every Claude after it. The recognizer's own spelling of that spot
/// is what was misheard, so when `heard` differs, its corrections are
/// learned too, but only those that end in a word the user actually wrote
/// in their fix (so the clean-up's own rewording is never learned).
///
/// What an active correction (in `rules`) wrote is not a mistake to learn
/// from either: it was matched by sound in that one place. And changing one
/// back (`undone`, see [`undo_into`]) is not a correction of its own.
fn learnable(
    typed: &str,
    heard: &str,
    edited: &str,
    dictionary: &[String],
    rules: &[Rule],
    undone: &[(String, String)],
) -> Vec<(String, String)> {
    let ours = |from: &str| rules.iter().any(|r| r.active && r.to == from);
    let in_dictionary = |word: &str| {
        dictionary
            .iter()
            .any(|d| d.trim().eq_ignore_ascii_case(word.trim()))
    };
    // As if the undone corrections had never applied.
    let mut typed = typed.to_string();
    for (from, to) in undone {
        for (start, end) in whole_spans(&typed, to).into_iter().rev() {
            typed.replace_range(start..end, from);
        }
    }
    let typed = typed.as_str();
    let mut fixes = corrections(typed, edited);
    fixes.retain(|fix| !undone.contains(fix));
    let mut found: Vec<(String, String)> = fixes
        .iter()
        .filter(|(from, _)| !in_dictionary(from) && !ours(from))
        .cloned()
        .collect();
    if heard.trim() != typed.trim() {
        for (from, to) in corrections(heard, edited) {
            let the_users_fix = fixes.iter().any(|(_, fixed)| *fixed == to);
            if the_users_fix
                && !in_dictionary(&from)
                && !ours(&from)
                && !found.contains(&(from.clone(), to.clone()))
            {
                found.push((from, to));
            }
        }
    }
    found
}

/// Stop the corrections the user just changed back: what one wrote is gone
/// from `edited`, and what it replaced is there again. Read from the text
/// itself rather than from [`learnable`], which drops every change to a
/// dictionary word, and learned words are dictionary words: changing 硬片
/// back to 影片 did nothing, time after time. Returns what was stopped.
fn undo_into(store: &mut Store, typed: &str, edited: &str, now: f64) -> Vec<(String, String)> {
    // Rewritten or cleared text says nothing about one word.
    if corrections(typed, edited).is_empty() {
        return Vec::new();
    }
    let mut undone = Vec::new();
    for rule in store.rules.iter_mut().filter(|r| r.active && !r.dismissed) {
        // Where one contains the other (Claude → Claude Code), count the
        // shorter only outside the longer.
        let count = |text: &str, what: &str, other: &str| {
            let longer = if other.len() > what.len() && find_ignoring_case(other, what, 0).is_some()
            {
                whole_spans(text, other)
            } else {
                Vec::new()
            };
            whole_spans(text, what)
                .into_iter()
                .filter(|&(s, e)| !longer.iter().any(|&(ls, le)| ls <= s && e <= le))
                .count()
        };
        let (from, to) = (rule.from.as_str(), rule.to.as_str());
        // Only the capitals differ (Github → GitHub): the same letters are
        // there before and after.
        let changed_back = if from.eq_ignore_ascii_case(to) {
            typed.matches(to).count() > edited.matches(to).count()
                && edited.matches(from).count() > typed.matches(from).count()
        } else {
            count(typed, to, from) > count(edited, to, from)
                && count(edited, from, to) > count(typed, from, to)
        };
        if changed_back {
            rule.active = false;
            rule.dismissed = true;
            rule.changed = now;
            undone.push((rule.from.clone(), rule.to.clone()));
        }
    }
    undone
}

/// Worth a dictionary entry: an English term, or two or more Chinese
/// characters (a name or term of art, not a lone particle).
fn is_term(word: &str) -> bool {
    word.chars().any(|c| c.is_ascii_alphabetic())
        || word.chars().filter(|c| c.is_alphabetic()).count() >= 2
}

/// Put `words` in the dictionary (once each) and in front of the
/// recognizer's list.
fn add_to_dictionary(app: &AppHandle, words: &[String]) {
    if words.is_empty() {
        return;
    }
    let mut cfg = config::get(app);
    let mut added = Vec::new();
    for word in words {
        if !cfg.vocab.iter().any(|w| w.eq_ignore_ascii_case(word)) {
            cfg.vocab.push(word.clone());
            added.push(word.clone());
        }
    }
    if !added.is_empty() {
        if let Err(e) = config::set(app, cfg) {
            warn!("Failed to add a learned word to the dictionary: {e}");
        }
        // Remembered as learning's, so it can leave again (see `tidy`). A word
        // the user already had is theirs and stays theirs.
        with_store(app, |store| {
            for word in added {
                if !store.words.iter().any(|w| w.eq_ignore_ascii_case(&word)) {
                    store.words.push(word);
                }
            }
            ((), true)
        });
    }
    super::asr_vocab::touch(app, words);
}

/// Keep the dictionary in step with what was learned (see [`tidy`]). Called
/// whenever corrections or the dictionary change, and at launch.
pub fn tidy_dictionary(app: &AppHandle) {
    let mut cfg = config::get(app);
    let outcome = with_store(app, |store| {
        let outcome = tidy(store, &cfg.vocab, now_ms());
        let changed = outcome.changed;
        (outcome, changed)
    });
    let changed = outcome.changed;
    if !outcome.drop.is_empty() {
        cfg.vocab.retain(|w| {
            !outcome
                .drop
                .iter()
                .any(|d| d.eq_ignore_ascii_case(w.trim()))
        });
        if let Err(e) = config::set(app, cfg) {
            warn!("Failed to take learned words out of the dictionary: {e}");
        }
    }
    if changed {
        debug!(
            "learn: {} learned word(s) left the dictionary, {} correction(s) stopped with the words the user removed",
            outcome.drop.len(),
            outcome.rules_off
        );
        super::sync::changed();
    }
}

/// What [`tidy`] did.
#[derive(Debug, Default, PartialEq)]
struct Tidied {
    /// Learned words to take out of the dictionary.
    drop: Vec<String>,
    /// Corrections stopped because the user removed the word they write.
    rules_off: usize,
    changed: bool,
}

/// A word learning added is in the dictionary only for the corrections that
/// write it, so:
/// - when none of them is in use any more (turned off by [`recheck`],
///   changed back by the user, or turned off on the dictionary page), the
///   word leaves the dictionary, and stops pulling the recognizer toward it;
/// - when the user takes the word out of the dictionary themselves, the
///   corrections that write it stop, for good ("sol" removed also stops
///   Sonnet → sol).
///
/// Words the user added are never touched.
fn tidy(store: &mut Store, vocab: &[String], now: f64) -> Tidied {
    let in_vocab = |word: &str| {
        vocab
            .iter()
            .any(|v| v.trim().eq_ignore_ascii_case(word.trim()))
    };
    let mut out = Tidied::default();

    let removed: Vec<String> = store
        .words
        .iter()
        .filter(|w| !in_vocab(w))
        .cloned()
        .collect();
    if !removed.is_empty() {
        for rule in store.rules.iter_mut().filter(|r| !r.dismissed) {
            if removed
                .iter()
                .any(|w| w.trim().eq_ignore_ascii_case(rule.to.trim()))
            {
                rule.active = false;
                rule.dismissed = true;
                rule.changed = now;
                out.rules_off += 1;
            }
        }
        store.words.retain(|w| in_vocab(w));
        out.changed = true;
    }

    let rules = &store.rules;
    let in_use = |word: &str| {
        rules
            .iter()
            .any(|r| r.active && !r.dismissed && r.to.trim().eq_ignore_ascii_case(word.trim()))
    };
    let (keep, drop): (Vec<String>, Vec<String>) = std::mem::take(&mut store.words)
        .into_iter()
        .partition(|w| in_use(w));
    store.words = keep;
    if !drop.is_empty() {
        out.changed = true;
    }
    out.drop = drop;
    out
}

/// Before learning recorded its words: a dictionary word that some learned
/// correction writes, and that isn't one of Moqi's starting words, was put
/// there by learning (the user's own words were rarely also a correction).
fn infer_learned_words(vocab: &[String], rules: &[Rule]) -> Vec<String> {
    vocab
        .iter()
        .filter(|w| {
            !config::DEFAULT_VOCAB
                .iter()
                .any(|d| d.eq_ignore_ascii_case(w.trim()))
                && rules
                    .iter()
                    .any(|r| r.to.trim().eq_ignore_ascii_case(w.trim()))
        })
        .cloned()
        .collect()
}

/// A misheard word rather than a reworded one (see the module docs). A fix
/// to an English term must sound like what was typed for it, and what was
/// typed must be long enough to replace everywhere: learned at once, 付費 →
/// grok (the user rewrote that part) turned every later 付費 into grok, and
/// S → x every S. Those now need making twice, like any rewording.
///
/// A common word (時間, 感到) is what the recognizer heard more often than
/// not: one same-sound fix of it is likely the user changing their mind
/// (時間 → 實踐 replaced every later 時間, seen on Windows 2026-10-09).
fn misheard(from: &str, to: &str) -> bool {
    if common_word(from) || counted(from) {
        return false;
    }
    if is_english(to) {
        same_letters(from, to) || (long_enough(from) && sounds_like_spelling(from, to))
    } else {
        sounds_alike(from, to)
    }
}

/// The common words (data/common_words.txt): about 2,700 everyday words of
/// two or more characters from jieba's word frequencies, in Simplified,
/// Traditional and Taiwan forms. 時間 is one; 時辰, 定位 and 代辦, which the
/// recognizer does write for 時程, 訂位 and 待辦, are not. Those come from
/// newspapers; data/common_words_more.txt adds what people here say (影片).
static COMMON_WORDS: Lazy<std::collections::HashSet<&'static str>> = Lazy::new(|| {
    include_str!("data/common_words.txt")
        .lines()
        .chain(include_str!("data/common_words_more.txt").lines())
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
});

fn common_word(word: &str) -> bool {
    COMMON_WORDS.contains(word.trim())
}

/// A number, alone or with its counter (第三批, 一次, 兩步): as everyday as
/// the common words, and far too many to list.
fn counted(word: &str) -> bool {
    let word = word.trim();
    let digits = word.strip_prefix('第').unwrap_or(word);
    let rest = digits.trim_start_matches(|c: char| "零一二兩三四五六七八九十百千萬".contains(c));
    rest.len() < digits.len() && rest.chars().count() <= 1
}

/// A character's usual reading (fuzzy, toneless).
fn usual_reading(c: char) -> Option<String> {
    use pinyin::ToPinyin;
    c.to_pinyin().map(|p| fuzzy(p.plain()))
}

/// Turn off the corrections of a common word made only once (CRITERIA 5, 6),
/// except those the user turned on by hand on the dictionary page: that is
/// the one change that doesn't come with a new sighting.
fn common_off(store: &mut Store, now: f64) -> usize {
    let mut off = 0;
    for rule in store.rules.iter_mut() {
        let by_hand = rule.changed > rule.last_seen;
        if rule.active
            && !rule.dismissed
            && !by_hand
            && rule.count < TIMES_TO_LEARN
            && (common_word(&rule.from) || counted(&rule.from))
        {
            rule.active = false;
            rule.changed = now;
            off += 1;
        }
    }
    off
}

/// Stop applying the rules that were learned at once but would now need
/// making twice. They stay on the dictionary page, off, and can be turned
/// back on there. Returns how many were turned off.
fn recheck(store: &mut Store, now: f64) -> usize {
    let mut off = 0;
    for rule in store.rules.iter_mut().filter(|r| r.active && !r.dismissed) {
        if rule.count < times_needed(&rule.from, &rule.to) {
            rule.active = false;
            rule.changed = now;
            off += 1;
        }
    }
    off
}

/// Stop applying the rules learned with punctuation at an end ("時間。 →
/// 實踐", "Grokbot， → grokbot"): they ate the mark wherever they applied.
/// Off, not removed, like [`recheck`]'s. Returns how many were turned off.
fn punctuated_off(store: &mut Store, now: f64) -> usize {
    let at_an_end = |s: &str| {
        let s = s.trim();
        s.chars().next().is_some_and(sentence_mark)
            || s.chars().next_back().is_some_and(sentence_mark)
    };
    let mut off = 0;
    for rule in store.rules.iter_mut().filter(|r| r.active && !r.dismissed) {
        if at_an_end(&rule.from) || at_an_end(&rule.to) {
            rule.active = false;
            rule.changed = now;
            off += 1;
        }
    }
    off
}

/// An English term: Latin letters, no Chinese ("OK 啦" is a rewording).
fn is_english(word: &str) -> bool {
    word.chars().any(|c| c.is_ascii_alphabetic()) && !word.chars().any(is_han)
}

/// Safe to replace wherever it appears: two Chinese characters or three
/// letters. One letter or a two-letter word (S, So) is part of too much.
fn long_enough(from: &str) -> bool {
    from.chars().filter(|&c| is_han(c)).count() >= 2
        || from.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 3
}

/// Only the spacing or the capitals differ (A I → AI, V3 → v3).
fn same_letters(from: &str, to: &str) -> bool {
    let letters = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let typed = letters(from);
    !typed.is_empty() && !from.chars().any(is_han) && typed == letters(to)
}

/// Whether an English term sounds like what the recognizer wrote for it, in
/// Chinese (蘇帕貝斯 → Supabase, 過客 → grok) or English (Cloud → Claude):
/// their consonants, grouped the way Mandarin hears English (b/p, d/t, g/k,
/// l/n/r, s/z/sh/j/x…), start the same and differ in at most half the places.
fn sounds_like_spelling(from: &str, to: &str) -> bool {
    let (a, b) = (consonants(from), consonants(to));
    match (a.first(), b.first()) {
        (Some(x), Some(y)) if x == y => edit_distance(&a, &b) * 2 <= a.len().max(b.len()),
        _ => false,
    }
}

/// The consonant classes of `s` (see [`sounds_like_spelling`]): P F M N T K S.
fn consonants(s: &str) -> Vec<char> {
    use pinyin::ToPinyin;
    let mut out = Vec::new();
    let mut word = String::new();
    for c in s.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphabetic() {
            word.push(c.to_ascii_lowercase());
            continue;
        }
        if !word.is_empty() {
            out.extend(english_consonants(&word));
            word.clear();
        }
        if let Some(reading) = c.to_pinyin() {
            out.extend(pinyin_consonants(reading.plain()));
        }
    }
    out
}

fn english_consonants(word: &str) -> Vec<char> {
    let mut letters: Vec<char> = word.chars().collect();
    letters.dedup(); // a doubled letter is one sound (Kalopp, Typeless)
    let vowel = |c: Option<&char>| matches!(c, Some('a' | 'e' | 'i' | 'o' | 'u' | 'y'));
    let mut out = Vec::new();
    for (i, &c) in letters.iter().enumerate() {
        let next = letters.get(i + 1);
        let soft = matches!(next, Some('e' | 'i' | 'y'));
        let class = match c {
            'b' | 'p' => "P",
            'f' => "F",
            'm' => "M",
            'n' | 'l' | 'r' => "N",
            'd' | 't' => "T",
            'k' | 'q' => "K",
            // The g of -ng (timing) is part of the n.
            'g' if i > 0 && letters[i - 1] == 'n' && !vowel(next) => "",
            'c' | 'g' if soft => "S",
            // ch is k before r or l (Chrome, Christmas, chlorine).
            'c' if next == Some(&'h') && matches!(letters.get(i + 2), Some('r' | 'l')) => "K",
            'c' if next == Some(&'h') => "S",
            'c' | 'g' => "K",
            'x' => "KS",
            'j' | 's' | 'z' => "S",
            // Vowels, and h w v y: Mandarin hears them as vowels or not at all.
            _ => "",
        };
        out.extend(class.chars());
    }
    out
}

/// One toneless pinyin syllable: its initial, and a final -n/-ng (or er).
fn pinyin_consonants(syllable: &str) -> Vec<char> {
    let (initial, rest) = match ["zh", "ch", "sh"]
        .iter()
        .find_map(|p| syllable.strip_prefix(p))
    {
        Some(rest) => ("S", rest),
        None => {
            let mut chars = syllable.chars();
            let class = match chars.next() {
                Some('b' | 'p') => "P",
                Some('f') => "F",
                Some('m') => "M",
                Some('d' | 't') => "T",
                Some('n' | 'l' | 'r') => "N",
                Some('g' | 'k') => "K",
                Some('j' | 'q' | 'x' | 'z' | 'c' | 's') => "S",
                Some('h' | 'y' | 'w') => "",
                _ => {
                    chars = syllable.chars(); // starts with its vowel
                    ""
                }
            };
            (class, chars.as_str())
        }
    };
    let final_n = rest.ends_with('n') || rest.ends_with("ng") || rest == "er";
    initial.chars().chain(final_n.then_some('N')).collect()
}

fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y {
                diagonal
            } else {
                1 + diagonal.min(above).min(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

/// How many times a correction must be seen before it is applied.
fn times_needed(from: &str, to: &str) -> u32 {
    if misheard(from, to) {
        1
    } else {
        TIMES_TO_LEARN
    }
}

/// Whether two Chinese spellings sound alike in Mandarin: the same number
/// of syllables, each sharing a reading (any reading of a 破音字), counting
/// the pairs a Taiwanese accent and the recognizer mix up as one (zh/z,
/// ch/c, sh/s, n/l, -ng/-n), the way input methods' 模糊音 do.
fn sounds_alike(a: &str, b: &str) -> bool {
    let (x, y) = (syllables(a), syllables(b));
    match (x, y) {
        (Some(x), Some(y)) => {
            !x.is_empty()
                && x.len() == y.len()
                && x.iter()
                    .zip(&y)
                    .all(|(p, q)| p.iter().any(|r| q.contains(r)))
        }
        _ => false,
    }
}

/// Each Chinese character's readings (fuzzy, toneless); punctuation and
/// spaces are skipped. None if `s` has anything else (Latin letters).
fn syllables(s: &str) -> Option<Vec<Vec<String>>> {
    use pinyin::ToPinyinMulti;
    let mut out = Vec::new();
    for c in s.chars() {
        if let Some(readings) = c.to_pinyin_multi() {
            out.push(readings.into_iter().map(|p| fuzzy(p.plain())).collect());
        } else if c.is_alphanumeric() {
            return None;
        }
    }
    Some(out)
}

fn fuzzy(syllable: &str) -> String {
    let mut s = syllable.to_string();
    for (from, to) in [("zh", "z"), ("ch", "c"), ("sh", "s"), ("l", "n")] {
        if let Some(rest) = s.strip_prefix(from) {
            s = format!("{to}{rest}");
            break;
        }
    }
    for (from, to) in [("ang", "an"), ("eng", "en"), ("ing", "in")] {
        if let Some(stem) = s.strip_suffix(from) {
            s = format!("{stem}{to}");
            break;
        }
    }
    s
}

/// Count `found` into the store (`taught`: corrected in Moqi itself); returns
/// the corrections that just became active.
fn learn_into(
    store: &mut Store,
    found: &[(String, String)],
    now: f64,
    taught: bool,
) -> Vec<(String, String)> {
    let mut learned = Vec::new();
    for (from, to) in found {
        // The user changed one of our corrections back: stop applying it.
        if let Some(rule) = store
            .rules
            .iter_mut()
            .find(|r| r.active && r.from == *to && r.to == *from)
        {
            rule.active = false;
            rule.dismissed = true;
            rule.changed = now;
            continue;
        }
        let index = match store
            .rules
            .iter()
            .position(|r| r.from == *from && r.to == *to)
        {
            Some(i) => i,
            None => {
                store.rules.push(Rule {
                    from: from.clone(),
                    to: to.clone(),
                    count: 0,
                    active: false,
                    dismissed: false,
                    last_seen: now,
                    changed: now,
                });
                store.rules.len() - 1
            }
        };
        let rule = &mut store.rules[index];
        if rule.dismissed {
            // Removed once, but the user just taught it again on purpose.
            if !taught {
                continue;
            }
            rule.dismissed = false;
        }
        rule.count += 1;
        rule.last_seen = now;
        rule.changed = now;
        if rule.count >= times_needed(from, to) && !rule.active {
            rule.active = true;
            learned.push((from.clone(), to.clone()));
            // One correction per word: the newest wins.
            for other in store.rules.iter_mut() {
                if other.from == *from && other.to != *to && other.active {
                    other.active = false;
                    other.changed = now;
                }
            }
        }
    }
    learned
}

/// Everything learned, for the dictionary page: in use first, newest first.
pub fn rules(app: &AppHandle) -> Vec<Rule> {
    let mut rules: Vec<Rule> = with_store(app, |s| {
        (
            s.rules.iter().filter(|r| !r.dismissed).cloned().collect(),
            false,
        )
    });
    rules.sort_by(|x, y| {
        y.active
            .cmp(&x.active)
            .then(y.last_seen.total_cmp(&x.last_seen))
    });
    rules
}

/// Start applying a correction now, or forget it for good.
pub fn set_rule(app: &AppHandle, from: &str, to: &str, active: bool) {
    let now = now_ms();
    with_store(app, |store| {
        let mut changed = false;
        for rule in store.rules.iter_mut().filter(|r| r.from == from) {
            if rule.to == to {
                rule.active = active;
                rule.dismissed = !active;
                rule.changed = now;
                changed = true;
            } else if active && rule.active {
                rule.active = false;
                rule.changed = now;
            }
        }
        ((), changed)
    });
    super::sync::changed();
    // Turned back on: its word returns to the dictionary; turned off: it
    // leaves, unless another correction still writes it.
    if active {
        add_to_dictionary(
            app,
            &dictionary_words(&[(from.to_string(), to.to_string())]),
        );
    }
    tidy_dictionary(app);
}

/// Every rule, removed ones included (sync needs them so a removal spreads).
pub fn all_rules(app: &AppHandle) -> Vec<Rule> {
    with_store(app, |s| (s.rules.clone(), false))
}

/// Replace every rule with the merged set from sync.
pub fn replace_rules(app: &AppHandle, rules: Vec<Rule>) {
    with_store(app, |s| {
        s.rules = rules;
        ((), true)
    });
    tidy_dictionary(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(a: &str, b: &str) -> Vec<(String, String)> {
        corrections(a, b)
    }
    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    #[test]
    fn finds_word_corrections() {
        assert_eq!(
            pairs("我們用蘇帕貝斯當資料庫", "我們用 Supabase 當資料庫"),
            vec![pair("蘇帕貝斯", "Supabase")]
        );
        assert_eq!(
            pairs("請用github登入", "請用 GitHub 登入"),
            vec![pair("github", "GitHub")]
        );
        assert_eq!(
            pairs("我想用 cloud code 寫", "我想用 Claude Code 寫"),
            vec![pair("cloud code", "Claude Code")]
        );
    }

    #[test]
    fn a_short_dictation_can_teach_a_term() {
        assert_eq!(
            pairs("打開蘇帕貝斯", "打開 Supabase"),
            vec![pair("蘇帕貝斯", "Supabase")]
        );
    }

    #[test]
    fn one_changed_character_keeps_its_neighbour() {
        assert_eq!(
            pairs("這周要交報告", "這週要交報告"),
            vec![pair("這周", "這週")]
        );
        assert_eq!(
            pairs("時辰很趕。", "時程很趕。"),
            vec![pair("時辰", "時程")]
        );
        // At the very start there is only the character after it.
        assert_eq!(pairs("周末見", "週末見"), vec![pair("周末", "週末")]);
    }

    #[test]
    fn sentence_punctuation_at_the_ends_is_not_learned() {
        // The user's two, on Windows: they retyped the punctuation too.
        assert_eq!(
            pairs("我們缺少的是時間。", "我們缺少的是實踐"),
            vec![pair("時間", "實踐")]
        );
        assert_eq!(
            pairs("問 Grokbot，它會說", "問 grokbot 它會說"),
            vec![pair("Grokbot", "grokbot")]
        );
        // A lone character still takes its neighbour, on the untouched side.
        assert_eq!(pairs("時辰。很趕", "時程很趕"), vec![pair("時辰", "時程")]);
        // Marks that are part of a term stay.
        assert_eq!(
            pairs("我在學西加加", "我在學 C++"),
            vec![pair("西加加", "C++")]
        );
    }

    #[test]
    fn rules_learned_with_punctuation_are_turned_off_once() {
        let rule = |from: &str, to: &str| Rule {
            from: from.into(),
            to: to.into(),
            count: 1,
            active: true,
            dismissed: false,
            last_seen: 1.0,
            changed: 1.0,
        };
        let mut store = Store {
            rules: vec![
                rule("時間。", "實踐"),
                rule("Grokbot，", "grokbot"),
                rule("make", "MAC"),
                rule("西加加", "C++"),
            ],
            criteria: 3,
            words: Vec::new(),
        };
        assert_eq!(punctuated_off(&mut store, 5.0), 2);
        let active: Vec<&str> = store
            .rules
            .iter()
            .filter(|r| r.active)
            .map(|r| r.from.as_str())
            .collect();
        assert_eq!(active, vec!["make", "西加加"]);
        // Off, not removed, like the recheck's.
        assert!(store.rules.iter().all(|r| !r.dismissed));
        assert_eq!(store.rules[0].changed, 5.0);
    }

    #[test]
    fn ignores_what_is_not_a_correction() {
        // Punctuation only.
        assert!(pairs("好啊，沒問題。", "好啊，沒問題").is_empty());
        // Added or removed words.
        assert!(pairs("明天開會", "明天下午開會").is_empty());
        assert!(pairs("嗯明天開會", "明天開會").is_empty());
        // Rewritten.
        assert!(pairs("明天下午三點開會", "改到禮拜五再說吧").is_empty());
        // Unchanged.
        assert!(pairs("一樣的句子", "一樣的句子").is_empty());
    }

    #[test]
    fn a_placeholder_after_sending_is_not_a_correction() {
        // What Windows reads in emptied fields (Claude Code in VS Code, a
        // Chrome textarea labelled "message").
        assert!(emptied("Ask Claude to edit…", "繼續。"));
        assert!(emptied("message", "請通知海德蘭，明天交稿。"));
        assert!(emptied("", "繼續。"));
        // Corrections keep some of the paste.
        assert!(!emptied("打開 Supabase", "打開蘇帕貝斯"));
        assert!(!emptied(
            "我們下週要跟Kalopp團隊開會。",
            "我們下週要跟卡洛普團隊開會。"
        ));
        assert!(!emptied("請用 GitHub 登入", "請用github登入"));
    }

    #[test]
    fn edited_span_needs_the_surroundings_untouched() {
        let base = "Re: 好\n明天開會\n謝謝";
        assert_eq!(
            edited_span(base, "明天開會", "Re: 好\n明天下午開會\n謝謝").as_deref(),
            Some("明天下午開會")
        );
        assert_eq!(
            edited_span(base, "明天開會", "Re: 不好\n明天開會\n謝謝"),
            None
        );
        assert_eq!(
            edited_span("明天開會", "明天開會", "明天開").as_deref(),
            Some("明天開")
        );
        assert_eq!(normalize("a\r\nb\rc\u{a0}d"), "a\nb\nc d");
    }

    #[test]
    fn an_english_term_gets_spaces_next_to_chinese() {
        let rules = vec![pair("卡洛普", "Kalopp")];
        assert_eq!(
            apply_rules("請把報告交給卡洛普團隊。", &rules, &[]),
            "請把報告交給 Kalopp 團隊。"
        );
        // Already spaced, or next to punctuation: nothing added.
        assert_eq!(apply_rules("交給 卡洛普。", &rules, &[]), "交給 Kalopp。");
    }

    #[test]
    fn applies_without_breaking_words() {
        let rules = vec![pair("cloud", "Claude"), pair("這周", "這週")];
        assert_eq!(
            apply_rules("cloud 說這周會 cloudy", &rules, &[]),
            "Claude 說這週會 cloudy"
        );
        let grow = vec![pair("Claude", "Claude Code")];
        let once = apply_rules("用 Claude 寫", &grow, &[]);
        assert_eq!(once, "用 Claude Code 寫");
        assert_eq!(apply_rules(&once, &grow, &[]), once);
    }

    #[test]
    fn a_rewording_needs_two_and_stops_when_undone() {
        let mut store = Store::default();
        let found = vec![pair("明天", "後天")];
        assert!(learn_into(&mut store, &found, 1.0, false).is_empty());
        assert!(!store.rules[0].active);
        assert_eq!(learn_into(&mut store, &found, 2.0, false), found);
        assert!(store.rules[0].active);
        // The user changed it back: no longer applied, never relearned.
        learn_into(&mut store, &[pair("後天", "明天")], 3.0, false);
        assert!(!store.rules[0].active && store.rules[0].dismissed);
        learn_into(&mut store, &found, 4.0, false);
        learn_into(&mut store, &found, 5.0, false);
        assert!(!store.rules[0].active);
    }

    #[test]
    fn an_english_term_is_learned_the_first_time() {
        let mut store = Store::default();
        let found = vec![pair("蘇帕貝斯", "Supabase")];
        assert_eq!(learn_into(&mut store, &found, 1.0, false), found);
        assert!(store.rules[0].active);
    }

    #[test]
    fn a_misheard_chinese_word_is_learned_at_once_a_rewording_twice() {
        let mut store = Store::default();
        let misheard = vec![pair("實做", "實作")];
        assert_eq!(learn_into(&mut store, &misheard, 1.0, false), misheard);
        let reworded = vec![pair("但是", "可是")];
        assert!(learn_into(&mut store, &reworded, 2.0, true).is_empty());
        assert_eq!(learn_into(&mut store, &reworded, 3.0, true), reworded);
    }

    #[test]
    fn an_english_fix_counts_as_misheard_only_if_it_sounds_like_the_typo() {
        // Taught or seen in the user's own corrections and the M0 replay.
        for (from, to) in [
            ("蘇帕貝斯", "Supabase"),
            ("Superbase", "Supabase"),
            ("過客", "grok"),
            ("深拓", "Zentro"),
            ("卡洛普", "Kalopp"),
            ("Cloud", "Claude"),
            ("Cloud Code", "Claude Code"),
            ("迷音", "meme"),
            ("他們也", "timing"),
            ("report", "repo"),
            ("web", "vibe"),
            ("Gomora", "Gumroad"),
            ("Type Plus", "Typeless"),
            ("Make", "mac"),
            ("過客，bot", "grokbot"),
            ("A I", "AI"),
            ("V3", "v3"),
        ] {
            assert!(misheard(from, to), "{from} -> {to}");
        }
        // Learned at once before 2026-10-08, and wrong everywhere after.
        for (from, to) in [
            ("付費", "grok"),
            ("S", "x"),
            ("So", "sol"),
            ("Google Bard", "bot"),
            ("的購", "的go"),
            ("SJS", "Next.js"),
            ("O K 了", "OK 啦"),
        ] {
            assert!(!misheard(from, to), "{from} -> {to}");
            assert_eq!(times_needed(from, to), TIMES_TO_LEARN, "{from} -> {to}");
        }
    }

    #[test]
    fn rules_learned_under_looser_criteria_are_turned_off_once() {
        let rule = |from: &str, to: &str| Rule {
            from: from.into(),
            to: to.into(),
            count: 1,
            active: true,
            dismissed: false,
            last_seen: 1.0,
            changed: 1.0,
        };
        let mut store = Store {
            rules: vec![rule("付費", "grok"), rule("過客", "grok"), rule("S", "x")],
            criteria: 0,
            words: Vec::new(),
        };
        assert_eq!(recheck(&mut store, 5.0), 2);
        let active: Vec<&str> = store
            .rules
            .iter()
            .filter(|r| r.active)
            .map(|r| r.from.as_str())
            .collect();
        assert_eq!(active, vec!["過客"]);
        // Off, not removed: the dictionary page can turn them back on.
        assert!(store.rules.iter().all(|r| !r.dismissed));
        assert_eq!(store.rules[0].changed, 5.0);
        // A correction made twice stays on.
        let mut twice = Store {
            rules: vec![Rule {
                count: 2,
                ..rule("付費", "grok")
            }],
            criteria: 0,
            words: Vec::new(),
        };
        assert_eq!(recheck(&mut twice, 5.0), 0);
    }

    fn active(from: &str, to: &str, on: bool) -> Rule {
        Rule {
            from: from.into(),
            to: to.into(),
            count: 1,
            active: on,
            dismissed: false,
            last_seen: 1.0,
            changed: 1.0,
        }
    }

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn words_learning_added_are_inferred_once() {
        // The user's store on 2026-10-08: every learned word was a rule's target.
        let rules = vec![
            active("Make", "mac", true),
            active("過客", "grok", true),
            active("S", "x", false),
            active("克勞德", "Claude", true),
        ];
        let vocab = words(&["Claude", "Supabase", "mac", "grok", "x", "默契"]);
        // Claude is one of Moqi's starting words: the user's, not learning's.
        assert_eq!(
            infer_learned_words(&vocab, &rules),
            words(&["mac", "grok", "x"])
        );
    }

    #[test]
    fn a_learned_word_leaves_when_no_correction_writes_it() {
        let mut store = Store {
            rules: vec![
                active("S", "x", false),
                active("Google Bard", "bot", false),
                active("Sonnet", "sol", true),
                active("So", "sol", false),
            ],
            criteria: CRITERIA,
            words: words(&["x", "bot", "sol"]),
        };
        let vocab = words(&["Claude", "x", "bot", "sol", "my own word"]);
        let done = tidy(&mut store, &vocab, 5.0);
        // sol stays: Sonnet → sol is still in use.
        assert_eq!(done.drop, words(&["x", "bot"]));
        assert_eq!(store.words, words(&["sol"]));
        assert_eq!(done.rules_off, 0);
        // Nothing left to do the second time.
        let vocab = words(&["Claude", "sol", "my own word"]);
        assert!(!tidy(&mut store, &vocab, 6.0).changed);
    }

    #[test]
    fn removing_a_learned_word_stops_the_corrections_that_write_it() {
        let mut store = Store {
            rules: vec![
                active("Sonnet", "sol", true),
                active("So", "sol", false),
                active("過客", "grok", true),
            ],
            criteria: CRITERIA,
            words: words(&["sol", "grok"]),
        };
        // The user took "sol" out of the dictionary.
        let done = tidy(&mut store, &words(&["grok"]), 7.0);
        assert_eq!(done.rules_off, 2);
        assert!(done.drop.is_empty());
        let sol: Vec<&Rule> = store.rules.iter().filter(|r| r.to == "sol").collect();
        // Off for good: not learned again from one more sighting.
        assert!(sol
            .iter()
            .all(|r| !r.active && r.dismissed && r.changed == 7.0));
        assert!(store.rules.iter().any(|r| r.to == "grok" && r.active));
        assert_eq!(store.words, words(&["grok"]));
    }

    #[test]
    fn the_users_own_words_are_never_touched() {
        let mut store = Store {
            rules: vec![active("S", "x", false)],
            criteria: CRITERIA,
            words: Vec::new(),
        };
        // "x" here is the user's (not in `words`): it stays, rule or no rule.
        let done = tidy(&mut store, &words(&["x"]), 5.0);
        assert_eq!(done, Tidied::default());
    }

    #[test]
    fn a_half_english_fix_is_not_applied_by_sound() {
        let rules = vec![pair("的購", "的go")];
        assert_eq!(apply_by_sound("做得夠好", &rules, &[]), "做得夠好");
    }

    #[test]
    fn a_common_word_needs_correcting_twice_even_when_it_sounds_alike() {
        // Same sound, but 時間 is what people say: seen once, it is more likely
        // the user changing their mind than the recognizer mishearing.
        for (from, to) in [
            ("時間", "實踐"),
            ("連接", "連結"),
            ("感到", "趕到"),
            ("时间", "实践"),
        ] {
            assert!(sounds_alike(from, to), "{from} -> {to}");
            assert!(!misheard(from, to), "{from} -> {to}");
            assert_eq!(times_needed(from, to), TIMES_TO_LEARN, "{from} -> {to}");
        }
        // Rare words the recognizer writes for what was said stay at once.
        for (from, to) in [("時辰", "時程"), ("定位", "訂位"), ("代辦", "待辦")] {
            assert!(misheard(from, to), "{from} -> {to}");
        }
    }

    #[test]
    fn common_word_rules_made_once_are_turned_off_once() {
        let mut store = Store {
            rules: vec![
                active("時間", "實踐", true),
                active("過客", "grok", true),
                Rule {
                    count: 2,
                    ..active("連接", "連結", true)
                },
            ],
            criteria: 4,
            words: Vec::new(),
        };
        assert_eq!(common_off(&mut store, 9.0), 1);
        let on: Vec<&str> = store
            .rules
            .iter()
            .filter(|r| r.active)
            .map(|r| r.from.as_str())
            .collect();
        // Made twice, so the user meant it.
        assert_eq!(on, vec!["過客", "連接"]);
        assert!(!store.rules[0].dismissed);
    }

    #[test]
    fn ch_before_r_is_a_k() {
        assert!(sounds_like_spelling("cron", "CHROME"));
        assert!(misheard("cron", "Chrome"));
    }

    #[test]
    fn misheard_words_sound_alike_rewordings_do_not() {
        for (a, b) in [
            ("實做", "實作"),
            ("先定", "先訂"),
            ("太滑", "太花"),
            ("這周", "這週"),
            ("時辰", "時程"), // -n / -ng
            ("果他", "果它"),
            ("流覽", "瀏覽"),
        ] {
            assert!(sounds_alike(a, b), "{a} / {b}");
        }
        for (a, b) in [
            ("但是", "可是"),
            ("這樣", "真的"),
            ("出來", "出現得"),
            ("明天", "後天"),
            ("那個你", "欸你"),
            ("Cloud", "Claude"),
        ] {
            assert!(!sounds_alike(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn only_misheard_terms_join_the_dictionary() {
        let learned = vec![
            pair("蘇帕貝斯", "Supabase"),
            pair("時辰", "時程"),
            pair("但是", "可是"),
            pair("周", "週"),
        ];
        assert_eq!(
            dictionary_words(&learned),
            vec!["Supabase".to_string(), "時程".to_string()]
        );
    }

    #[test]
    fn a_taught_correction_is_learned_again_even_if_removed_before() {
        let mut store = Store::default();
        let found = vec![pair("時辰", "時程")];
        assert_eq!(learn_into(&mut store, &found, 1.0, true), found);
        assert!(store.rules[0].active);
        // Removed on the dictionary page, then taught again on purpose.
        store.rules[0].active = false;
        store.rules[0].dismissed = true;
        assert_eq!(learn_into(&mut store, &found, 2.0, true), found);
        assert!(store.rules[0].active && !store.rules[0].dismissed);
    }

    #[test]
    fn an_english_term_replaces_any_spelling_that_sounds_like_the_taught_one() {
        let rules = vec![pair("深拓", "Zentro"), pair("時辰", "時程")];
        // A new spelling of the same sound.
        assert_eq!(
            apply_by_sound("請用申拓系統處理", &rules, &[]),
            "請用 Zentro 系統處理"
        );
        // Chinese-to-Chinese corrections stay exact: 實誠 is a real word.
        assert_eq!(apply_by_sound("他很實誠", &rules, &[]), "他很實誠");
        // Nothing that sounds different is touched.
        assert_eq!(apply_by_sound("請用深度系統", &rules, &[]), "請用深度系統");
    }

    #[test]
    fn a_dictionary_word_the_clean_up_put_in_is_not_learned_away() {
        let dictionary = vec!["Claude".to_string()];
        // Heard 卡洛普, the clean-up made it Claude, the user wrote Kalopp.
        assert_eq!(
            learnable(
                "請把報告交給 Claude 團隊。",
                "請把報告交給卡洛普團隊。",
                "請把報告交給 Kalopp 團隊。",
                &dictionary,
                &[],
                &[]
            ),
            vec![pair("卡洛普", "Kalopp")]
        );
        // The clean-up's own changes (a removed filler, 然後 -> 接著) are not
        // the user's fix and are not learned from what was heard.
        assert_eq!(
            learnable(
                "接著我們用蘇帕貝斯當後端的資料庫。",
                "嗯然後我們用蘇帕貝斯當後端的資料庫。",
                "接著我們用 Supabase 當後端的資料庫。",
                &[],
                &[],
                &[]
            ),
            vec![pair("蘇帕貝斯", "Supabase")]
        );
    }

    #[test]
    fn terms_worth_a_dictionary_entry() {
        assert!(is_term("Supabase"));
        assert!(is_term("時程"));
        assert!(is_term("默契"));
        assert!(!is_term("週"));
        assert!(!is_term("，"));
    }

    #[test]
    fn the_newest_correction_of_a_word_wins() {
        let mut store = Store::default();
        for _ in 0..2 {
            learn_into(&mut store, &[pair("時辰", "時程")], 1.0, false);
        }
        for _ in 0..2 {
            learn_into(&mut store, &[pair("時辰", "時間")], 2.0, false);
        }
        let active: Vec<_> = store.rules.iter().filter(|r| r.active).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].to, "時間");
    }

    #[test]
    fn changing_a_correction_back_stops_it_even_for_a_dictionary_word() {
        // (rule, what Moqi typed with it, what the user changed it back to)
        for (from, to, typed, edited) in [
            ("影片", "硬片", "我想硬片看看", "我想影片看看"),
            ("Code", "Kodi", "打開 Kodi 看看", "打開 Code 看看"),
            ("cloud", "Claude", "放到 Claude 上", "放到 cloud 上"),
            // Learned at the start of a text, changed back in the middle.
            ("周末", "週末", "這週末見", "這周末見"),
            ("Github", "GitHub", "打開 GitHub 看看", "打開 Github 看看"),
        ] {
            let mut store = Store {
                rules: vec![active(from, to, true)],
                criteria: CRITERIA,
                words: words(&[to]),
            };
            // Learning put the word in the dictionary, as it does in the app.
            let dictionary = words(&[to]);
            let undone = undo_into(&mut store, typed, edited, 9.0);
            assert_eq!(undone, vec![pair(from, to)], "{from} -> {to}");
            assert!(!store.rules[0].active && store.rules[0].dismissed);
            // The change back is not learned as a correction of its own.
            let found = learnable(typed, typed, edited, &dictionary, &store.rules, &undone);
            assert!(found.is_empty(), "{found:?}");
            // And the word leaves the dictionary with it.
            assert_eq!(tidy(&mut store, &dictionary, 10.0).drop, words(&[to]));
        }
    }

    #[test]
    fn other_edits_do_not_stop_a_correction() {
        let rule = || Store {
            rules: vec![active("深拓", "Zentro", true)],
            criteria: CRITERIA,
            words: words(&["Zentro"]),
        };
        for (typed, edited) in [
            // Another word was fixed.
            ("用 Zentro 處理時辰", "用 Zentro 處理時程"),
            // The term was replaced by something else.
            ("用 Zentro 處理", "用 Kalopp 處理"),
            // Matched by sound in the wrong place: that place, not the rule.
            ("請 Zentro 展業務", "請申拓展業務"),
            // Deleted, or the sentence rewritten.
            ("用 Zentro 處理", "處理"),
        ] {
            let mut store = rule();
            assert!(undo_into(&mut store, typed, edited, 9.0).is_empty());
            assert!(store.rules[0].active, "{typed} -> {edited}");
            let dictionary = words(&["Zentro"]);
            let found = learnable(typed, typed, edited, &dictionary, &store.rules, &[]);
            assert!(found.iter().all(|(from, _)| from != "Zentro"), "{found:?}");
        }
    }

    #[test]
    fn a_term_containing_the_corrected_word_is_left_whole() {
        let rules = vec![pair("cloud code", "Claude Code"), pair("Code", "Kodi")];
        let dictionary = words(&["Claude Code"]);
        assert_eq!(
            correct("打開 Claude Code 寫", &rules, &dictionary),
            "打開 Claude Code 寫"
        );
        // Also when another correction just wrote it.
        assert_eq!(
            correct("打開 cloud code 寫", &rules, &[]),
            "打開 Claude Code 寫"
        );
        // On its own it is still corrected.
        assert_eq!(correct("打開 Code 寫", &rules, &dictionary), "打開 Kodi 寫");
    }

    #[test]
    fn an_ordinary_word_that_ends_a_name_is_left_alone() {
        let rules = vec![pair("Cloud", "Claude"), pair("Evan", "Kalopp")];
        for text in ["放在 Google Cloud 上", "用Google Cloud 存"] {
            assert_eq!(correct(text, &rules, &[]), text);
        }
        assert_eq!(correct("問 Cloud 看看", &rules, &[]), "問 Claude 看看");
        assert_eq!(correct("用 Cloud 寫", &rules, &[]), "用 Claude 寫");
        // A person's name after another word is still the name.
        assert_eq!(
            correct("寫給 Dear Evan 的信", &rules, &[]),
            "寫給 Dear Kalopp 的信"
        );
    }

    #[test]
    fn corrections_do_not_cut_everyday_words_in_two() {
        let rules = vec![
            pair("過客", "grok"),
            pair("民音", "memes"),
            pair("夢娜", "mona"),
            pair("於自", "於至"),
        ];
        for text in [
            "我們需要討論一下",
            "如果可以的話",
            "如果可能的話",
            "效果可能不好",
            "水果客人",
            "通過客戶的審核",
            "這句名言很好",
            "關於自己的事",
        ] {
            assert_eq!(correct(text, &rules, &[]), text);
        }
        // Where it stands on its own, it is corrected, however it is spelled.
        assert_eq!(correct("我問過客這件事", &rules, &[]), "我問 grok 這件事");
        assert_eq!(correct("請用果客回答", &rules, &[]), "請用 grok 回答");
        // A dictionary word is left whole like an everyday one.
        let own = words(&["果客文創"]);
        assert_eq!(correct("找果客文創設計", &rules, &own), "找果客文創設計");
    }

    #[test]
    fn everyday_words_and_numbers_need_correcting_twice() {
        for (from, to) in [
            ("影片", "硬片"),
            ("帳號", "長號"),
            ("第三批", "ftp"),
            ("一次", "依次"),
            ("兩步", "兩部"),
        ] {
            assert_eq!(times_needed(from, to), TIMES_TO_LEARN, "{from} -> {to}");
        }
        // Not a number with its counter.
        assert!(!counted("一次函數") && !counted("時辰") && !counted("第"));
    }

    #[test]
    fn a_common_word_rule_turned_on_by_hand_stays_on() {
        let mut store = Store {
            rules: vec![
                active("影片", "硬片", true),
                Rule {
                    changed: 2.0, // last_seen is 1.0
                    ..active("帳號", "長號", true)
                },
            ],
            criteria: 5,
            words: Vec::new(),
        };
        assert_eq!(common_off(&mut store, 9.0), 1);
        assert!(!store.rules[0].active && store.rules[1].active);
    }
}
