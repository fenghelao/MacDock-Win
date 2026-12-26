//! M4.1 Explorer popup filtering logic (pure; no Windows dependency).
//!
//! The popup lists two sections: items of the Explorer folder in front
//! (fuzzy-matched on *both* the display name and the real file name, because
//! Explorer hides extensions by default — pitfall #9) and whole-disk FTS5
//! results. Items are identified by their shell identity, never by a view
//! index (pitfall #7): the file-system path derived from the item's PIDL, or
//! the raw PIDL bytes for virtual items (pitfall #8). Whole-disk hits that are
//! already listed in the folder section are dropped, and usage statistics
//! (M2 `usage_stats`) lift frequently opened items within a match tier.
//!
//! Queries are debounced by the popup and tagged with a generation; the
//! [`QueryGate`] rejects late requests and lets an in-flight FTS5 query abort
//! as soon as a newer one is admitted (pitfall #12).

use crate::search::SearchResult;
use crate::shell_explorer::FolderItem;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Most folder rows sent to the popup for one query.
pub const FOLDER_LIMIT: usize = 200;
/// Most whole-disk rows sent to the popup for one query.
pub const GLOBAL_LIMIT: usize = 12;

const EXACT: i64 = 1_000;
const EXACT_STEM: i64 = 950;
const PREFIX: i64 = 800;
const WORD: i64 = 650;
const SUBSTRING: i64 = 500;
const SUBSEQUENCE: i64 = 200;
/// Usage can reorder items inside a tier but never lift one over the next
/// tier (tiers are 150 apart).
const USAGE_CAP: i64 = 148;

/// Shell identity of an item, used for de-duplication and usage lookup.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Identity {
    /// Normalized file-system path (case-folded, `\` separators).
    Path(String),
    /// Absolute PIDL bytes of an item without a file-system path.
    Pidl(Vec<u8>),
}

impl Identity {
    pub fn of(path: Option<&str>, pidl: &[u8]) -> Self {
        match path.map(normalize_path).filter(|path| !path.is_empty()) {
            Some(path) => Identity::Path(path),
            None => Identity::Pidl(pidl.to_vec()),
        }
    }
}

/// Canonical form of a Windows path for comparisons: `\\?\` removed, `/`
/// turned into `\`, trailing separators dropped (except a drive root) and
/// case folded.
pub fn normalize_path(path: &str) -> String {
    let path = path.trim();
    let path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
    };
    let mut normalized: String = path
        .chars()
        .map(|character| if character == '/' { '\\' } else { character })
        .flat_map(char::to_lowercase)
        .collect();
    while normalized.ends_with('\\') && !(normalized.len() == 3 && normalized.ends_with(":\\")) {
        normalized.pop();
    }
    if normalized.len() == 2 && normalized.ends_with(':') {
        normalized.push('\\');
    }
    normalized
}

/// How often and how recently an item was opened (from `usage_stats`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub open_count: i64,
    pub recency_hours: i64,
}

pub type UsageMap = HashMap<Identity, Usage>;

pub fn usage_bonus(usage: Option<&Usage>) -> i64 {
    usage.map_or(0, |usage| {
        let frequency = usage.open_count.clamp(0, 20) * 5;
        let recency = 48 - usage.recency_hours.clamp(0, 48);
        (frequency + recency).min(USAGE_CAP)
    })
}

/// A parsed filter query: lower-cased whitespace-separated tokens that must
/// all match.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    text: String,
    tokens: Vec<Vec<char>>,
}

impl Query {
    pub fn parse(text: &str) -> Self {
        Self {
            text: text.trim().to_owned(),
            tokens: text.split_whitespace().map(lower_chars).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// Score of a matched name plus the matched character positions in the
/// *display* name (for highlighting).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameMatch {
    pub score: i64,
    pub positions: Vec<usize>,
}

fn lower_chars(text: &str) -> Vec<char> {
    text.chars()
        .map(|character| character.to_lowercase().next().unwrap_or(character))
        .collect()
}

fn is_boundary(original: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let previous = original[index - 1];
    let current = original[index];
    !previous.is_alphanumeric() || (previous.is_lowercase() && current.is_uppercase())
}

fn stem_len(chars: &[char]) -> usize {
    chars
        .iter()
        .rposition(|character| *character == '.')
        .filter(|dot| *dot > 0)
        .unwrap_or(chars.len())
}

fn match_token(token: &[char], lower: &[char], original: &[char]) -> Option<(i64, Vec<usize>)> {
    let length = token.len();
    if length == 0 || length > lower.len() {
        return None;
    }
    let extra = (lower.len() - length).min(40) as i64 / 4;
    let span = |start: usize| (start..start + length).collect::<Vec<_>>();
    if lower == token {
        return Some((EXACT, span(0)));
    }
    if stem_len(lower) == length && lower.starts_with(token) {
        return Some((EXACT_STEM, span(0)));
    }
    if lower.starts_with(token) {
        return Some((PREFIX - extra, span(0)));
    }
    let mut first = None;
    for start in 1..=lower.len() - length {
        if &lower[start..start + length] == token {
            if is_boundary(original, start) {
                return Some((WORD - extra, span(start)));
            }
            first.get_or_insert(start);
        }
    }
    if let Some(start) = first {
        return Some((SUBSTRING - extra, span(start)));
    }
    // Ordered subsequence (greedy, leftmost), e.g. "qrn" in "Quarterly Notes".
    let mut positions = Vec::with_capacity(length);
    let mut cursor = 0;
    for character in token {
        let found = lower[cursor..]
            .iter()
            .position(|candidate| candidate == character)?
            + cursor;
        positions.push(found);
        cursor = found + 1;
    }
    let contiguous = positions
        .windows(2)
        .filter(|pair| pair[1] == pair[0] + 1)
        .count() as i64;
    let boundaries = positions
        .iter()
        .filter(|index| is_boundary(original, **index))
        .count() as i64;
    let gaps = (positions[length - 1] - positions[0] + 1 - length).min(60) as i64;
    let score =
        (SUBSEQUENCE + contiguous * 15 + boundaries * 12 - gaps - extra).min(SUBSTRING - 20);
    Some((score, positions))
}

fn match_name(query: &Query, name: &str) -> Option<NameMatch> {
    let original: Vec<char> = name.chars().collect();
    let lower = lower_chars(name);
    let mut score = 0;
    let mut positions = Vec::new();
    for token in &query.tokens {
        let (token_score, token_positions) = match_token(token, &lower, &original)?;
        score += token_score;
        positions.extend(token_positions);
    }
    positions.sort_unstable();
    positions.dedup();
    Some(NameMatch { score, positions })
}

/// Matches `query` against an item's display name and its real file name
/// (which carries the extension Explorer may hide). Highlight positions always
/// refer to the display name.
pub fn match_item(query: &Query, display_name: &str, file_name: &str) -> Option<NameMatch> {
    if query.is_empty() {
        return Some(NameMatch {
            score: 0,
            positions: Vec::new(),
        });
    }
    let on_display = match_name(query, display_name);
    let on_file = if file_name.is_empty() || file_name == display_name {
        None
    } else {
        match_name(query, file_name)
    };
    match (on_display, on_file) {
        (Some(display), Some(file)) if file.score > display.score => {
            Some(project_positions(file, display_name, file_name))
        }
        (Some(display), _) => Some(display),
        (None, Some(file)) => Some(project_positions(file, display_name, file_name)),
        (None, None) => None,
    }
}

/// File-name positions are only meaningful on the display name when the
/// display name is the file name with its extension hidden.
fn project_positions(mut found: NameMatch, display_name: &str, file_name: &str) -> NameMatch {
    let display = lower_chars(display_name);
    let file = lower_chars(file_name);
    if file.starts_with(&display) {
        found.positions.retain(|index| *index < display.len());
    } else {
        found.positions.clear();
    }
    found
}

/// One matched item of the current folder: its position in the snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderHit {
    pub index: usize,
    pub score: i64,
    pub positions: Vec<usize>,
}

/// Filters the folder snapshot. An empty query keeps Explorer's view order;
/// otherwise the best matches come first (ties: shorter name, view order).
/// Returns at most `limit` hits and the total number of matches.
pub fn filter_folder(
    items: &[FolderItem],
    query: &Query,
    usage: &UsageMap,
    limit: usize,
) -> (Vec<FolderHit>, usize) {
    if query.is_empty() {
        let hits = items
            .iter()
            .enumerate()
            .take(limit)
            .map(|(index, _)| FolderHit {
                index,
                score: 0,
                positions: Vec::new(),
            })
            .collect();
        return (hits, items.len());
    }
    let mut hits: Vec<FolderHit> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let found = match_item(query, &item.display_name, &item.file_name)?;
            let bonus = usage_bonus(usage.get(&item.identity()));
            Some(FolderHit {
                index,
                score: found.score + bonus,
                positions: found.positions,
            })
        })
        .collect();
    let total = hits.len();
    hits.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| {
                items[left.index]
                    .display_name
                    .chars()
                    .count()
                    .cmp(&items[right.index].display_name.chars().count())
            })
            .then_with(|| left.index.cmp(&right.index))
    });
    hits.truncate(limit);
    (hits, total)
}

/// Which popup section a row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Folder,
    Global,
}

/// A popup row. `key` is `f<snapshot index>` or `g<item id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub key: String,
    pub section: Section,
    pub name: String,
    /// Real file name when it differs from the display name (folder rows) or
    /// the containing folder (whole-disk rows).
    pub detail: String,
    pub is_folder: bool,
    pub positions: Vec<usize>,
}

/// Parses a row key back into its section and id.
pub fn parse_key(key: &str) -> Option<(Section, i64)> {
    let (section, id) = match key.split_at_checked(1)? {
        ("f", id) => (Section::Folder, id),
        ("g", id) => (Section::Global, id),
        _ => return None,
    };
    id.parse::<i64>()
        .ok()
        .filter(|id| *id >= 0)
        .map(|id| (section, id))
}

pub fn folder_rows(items: &[FolderItem], hits: Vec<FolderHit>) -> Vec<Row> {
    hits.into_iter()
        .filter_map(|hit| {
            let item = items.get(hit.index)?;
            let detail = if item.file_name.is_empty() || item.file_name == item.display_name {
                String::new()
            } else {
                item.file_name.clone()
            };
            Some(Row {
                key: format!("f{}", hit.index),
                section: Section::Folder,
                name: item.display_name.clone(),
                detail,
                is_folder: item.is_folder,
                positions: hit.positions,
            })
        })
        .collect()
}

/// Whole-disk rows: FTS5 order kept, items already in the folder section and
/// repeated identities dropped.
pub fn global_rows(
    hits: Vec<SearchResult>,
    folder: &HashSet<Identity>,
    query: &Query,
    limit: usize,
) -> Vec<Row> {
    let mut seen = HashSet::new();
    hits.into_iter()
        .filter(|hit| {
            let identity = Identity::Path(normalize_path(&hit.path));
            !folder.contains(&identity) && seen.insert(identity)
        })
        .take(limit)
        .map(|hit| {
            let positions = match_item(query, &hit.name, &hit.name)
                .map(|found| found.positions)
                .unwrap_or_default();
            let detail = std::path::Path::new(&hit.path)
                .parent()
                .map(|parent| parent.to_string_lossy().into_owned())
                .unwrap_or_default();
            Row {
                key: format!("g{}", hit.id),
                section: Section::Global,
                name: hit.name,
                detail,
                is_folder: hit.kind == "directory",
                positions,
            }
        })
        .collect()
}

/// Result of one popup query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Filtered {
    pub global_error: Option<String>,
    pub generation: u64,
    pub folder: Vec<Row>,
    /// Folder matches before truncation to [`FOLDER_LIMIT`].
    pub folder_total: usize,
    pub global: Vec<Row>,
}

/// Admits query generations in order and cancels superseded ones.
///
/// A popup session starts a new epoch; within it the popup numbers its
/// debounced queries 1, 2, 3, ... A request older than the newest admitted
/// one is refused outright, and every admitted [`Ticket`] turns stale as soon
/// as a newer generation is admitted — the FTS5 query polls it through
/// SQLite's progress handler and stops.
#[derive(Debug, Clone, Default)]
pub struct QueryGate {
    latest: Arc<AtomicU64>,
}

#[derive(Debug, Clone)]
pub struct Ticket {
    value: u64,
    latest: Arc<AtomicU64>,
}

impl Ticket {
    pub fn is_current(&self) -> bool {
        self.latest.load(Ordering::SeqCst) == self.value
    }

    pub fn generation(&self) -> u64 {
        self.value & u64::from(u32::MAX)
    }
}

impl QueryGate {
    /// Starts a new popup session: every earlier ticket becomes stale.
    pub fn new_epoch(&self) {
        let latest = self.latest.load(Ordering::SeqCst);
        let epoch = (latest >> 32) + 1;
        self.latest.store(epoch << 32, Ordering::SeqCst);
    }

    /// Admits `generation` of the current epoch unless a newer (or the same)
    /// generation was admitted already.
    pub fn admit(&self, generation: u32) -> Option<Ticket> {
        let mut latest = self.latest.load(Ordering::SeqCst);
        loop {
            let value = (latest & !u64::from(u32::MAX)) | u64::from(generation);
            if value <= latest {
                return None;
            }
            match self
                .latest
                .compare_exchange(latest, value, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => {
                    return Some(Ticket {
                        value,
                        latest: Arc::clone(&self.latest),
                    })
                }
                Err(actual) => latest = actual,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(display: &str, file: &str, path: Option<&str>) -> FolderItem {
        FolderItem {
            pidl: display.as_bytes().to_vec(),
            display_name: display.into(),
            file_name: file.into(),
            path: path.map(Into::into),
            is_folder: false,
        }
    }

    fn names(items: &[FolderItem], hits: &[FolderHit]) -> Vec<String> {
        hits.iter()
            .map(|hit| items[hit.index].display_name.clone())
            .collect()
    }

    #[test]
    fn tiers_rank_exact_prefix_word_substring_subsequence() {
        let query = Query::parse("note");
        let score = |name: &str| match_item(&query, name, name).map(|found| found.score);
        let exact = score("note").unwrap();
        let stem = score("note.txt").unwrap();
        let prefix = score("notebook").unwrap();
        let word = score("my note").unwrap();
        let camel = score("MyNotes").unwrap();
        let inner = score("denotes").unwrap();
        let sparse = score("n_o_t_e").unwrap();
        assert!(exact > stem && stem > prefix && prefix > word);
        assert!(word > inner);
        assert!(camel > inner, "camel-case hump counts as a word start");
        assert!(inner > sparse);
        assert_eq!(score("nothing"), None);
    }

    #[test]
    fn matches_hidden_extensions_through_the_real_file_name() {
        // Explorer shows "Report" for Report.docx when extensions are hidden.
        let query = Query::parse("report.do");
        let found = match_item(&query, "Report", "Report.docx").unwrap();
        assert_eq!(found.positions, vec![0, 1, 2, 3, 4, 5]);
        let query = Query::parse("docx");
        assert!(match_item(&query, "Report", "Report.docx").is_some());
        assert!(match_item(&query, "Report", "").is_none());
        // A localized display name ("文档" for Documents) matches either way,
        // but positions never point into the other name.
        let found = match_item(&Query::parse("documents"), "文档", "Documents").unwrap();
        assert!(found.positions.is_empty());
        let found = match_item(&Query::parse("文档"), "文档", "Documents").unwrap();
        assert_eq!(found.positions, vec![0, 1]);
    }

    #[test]
    fn every_token_must_match_and_case_is_ignored() {
        let found = match_item(&Query::parse("QUART notes"), "Quarterly Notes.txt", "").unwrap();
        assert_eq!(found.positions, (0..5).chain(10..15).collect::<Vec<_>>());
        assert!(match_item(&Query::parse("quart zebra"), "Quarterly Notes.txt", "").is_none());
    }

    #[test]
    fn folder_filter_ranks_matches_and_keeps_view_order_when_empty() {
        let items = vec![
            item(
                "budget 2026.xlsx",
                "budget 2026.xlsx",
                Some(r"C:\W\budget 2026.xlsx"),
            ),
            item("Budget", "Budget", Some(r"C:\W\Budget")),
            item(
                "old-budget.txt",
                "old-budget.txt",
                Some(r"C:\W\old-budget.txt"),
            ),
            item("photos", "photos", Some(r"C:\W\photos")),
        ];
        let usage = UsageMap::new();
        let (hits, total) = filter_folder(&items, &Query::parse("budget"), &usage, 10);
        assert_eq!(total, 3);
        assert_eq!(
            names(&items, &hits),
            vec!["Budget", "budget 2026.xlsx", "old-budget.txt"]
        );
        let (hits, total) = filter_folder(&items, &Query::parse("  "), &usage, 2);
        assert_eq!(total, 4);
        assert_eq!(names(&items, &hits), vec!["budget 2026.xlsx", "Budget"]);
    }

    #[test]
    fn usage_reorders_within_a_tier_but_not_across_tiers() {
        let items = vec![
            item("report-a.txt", "report-a.txt", Some(r"C:\W\report-a.txt")),
            item("report-b.txt", "report-b.txt", Some(r"C:\W\report-b.txt")),
            item(
                "my report.txt",
                "my report.txt",
                Some(r"C:\W\my report.txt"),
            ),
        ];
        let mut usage = UsageMap::new();
        usage.insert(
            Identity::of(Some(r"c:/w/REPORT-B.txt"), &[]),
            Usage {
                open_count: 3,
                recency_hours: 1,
            },
        );
        usage.insert(
            Identity::of(Some(r"C:\W\my report.txt"), &[]),
            Usage {
                open_count: 500,
                recency_hours: 0,
            },
        );
        let (hits, _) = filter_folder(&items, &Query::parse("report"), &usage, 10);
        assert_eq!(
            names(&items, &hits),
            vec!["report-b.txt", "report-a.txt", "my report.txt"]
        );
        assert!(usage_bonus(usage.values().max_by_key(|usage| usage.open_count)) <= USAGE_CAP);
    }

    #[test]
    fn identities_prefer_paths_and_fall_back_to_pidls() {
        assert_eq!(
            Identity::of(Some(r"\\?\C:\Work\A.txt"), &[1, 2]),
            Identity::of(Some("c:/work/a.txt/"), &[9])
        );
        assert_eq!(
            Identity::of(None, &[1, 2, 0, 0]),
            Identity::Pidl(vec![1, 2, 0, 0])
        );
        assert_eq!(normalize_path("D:"), r"d:\");
        assert_eq!(normalize_path(r"D:\"), r"d:\");
        assert_eq!(normalize_path(r"\\?\UNC\srv\Share\"), r"\\srv\share");
    }

    fn hit(id: i64, name: &str, path: &str) -> SearchResult {
        SearchResult {
            id,
            kind: "file".into(),
            name: name.into(),
            path: path.into(),
            score: 0,
        }
    }

    #[test]
    fn global_rows_drop_items_already_listed_in_the_folder() {
        let items = [
            item("Plan", "Plan.docx", Some(r"C:\Work\Plan.docx")),
            // A virtual item (no path) never collides with a file hit.
            item("This PC", "::{20D04FE0}", None),
        ];
        let folder: HashSet<Identity> = items.iter().map(FolderItem::identity).collect();
        let hits = vec![
            hit(1, "Plan.docx", "c:/work/plan.docx"),
            hit(2, "Plan.docx", r"D:\Backup\Plan.docx"),
            hit(3, "Planning.md", r"D:\Notes\Planning.md"),
            hit(4, "Plan.docx", r"\\?\D:\Backup\Plan.docx"),
        ];
        let rows = global_rows(hits, &folder, &Query::parse("plan"), 10);
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(keys, vec!["g2", "g3"]);
        assert_eq!(rows[0].detail, r"D:\Backup");
        assert_eq!(rows[1].positions, vec![0, 1, 2, 3]);
        let rows = global_rows(
            vec![hit(5, "a", r"C:\a"), hit(6, "b", r"C:\b")],
            &HashSet::new(),
            &Query::parse(""),
            1,
        );
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn folder_rows_show_the_real_name_when_it_differs() {
        let items = [
            item("Plan", "Plan.docx", None),
            item("a.txt", "a.txt", None),
        ];
        let rows = folder_rows(
            &items,
            vec![
                FolderHit {
                    index: 1,
                    score: 0,
                    positions: vec![],
                },
                FolderHit {
                    index: 0,
                    score: 0,
                    positions: vec![0],
                },
                FolderHit {
                    index: 7,
                    score: 0,
                    positions: vec![],
                },
            ],
        );
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].key.as_str(), rows[0].detail.as_str()), ("f1", ""));
        assert_eq!(
            (rows[1].key.as_str(), rows[1].detail.as_str()),
            ("f0", "Plan.docx")
        );
    }

    #[test]
    fn row_keys_round_trip() {
        assert_eq!(parse_key("f12"), Some((Section::Folder, 12)));
        assert_eq!(parse_key("g7"), Some((Section::Global, 7)));
        for bad in ["", "f", "x1", "f-1", "g1.5", "文1"] {
            assert_eq!(parse_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn gate_refuses_late_generations_and_cancels_superseded_tickets() {
        let gate = QueryGate::default();
        gate.new_epoch();
        let first = gate.admit(1).unwrap();
        assert!(first.is_current());
        let third = gate.admit(3).unwrap();
        assert!(!first.is_current(), "superseded ticket must turn stale");
        assert!(third.is_current());
        assert_eq!(third.generation(), 3);
        // A slower request for generation 2 arrives after 3: refused.
        assert!(gate.admit(2).is_none());
        assert!(gate.admit(3).is_none());
        // A new popup session restarts numbering and invalidates old tickets.
        gate.new_epoch();
        assert!(!third.is_current());
        let fresh = gate.admit(1).unwrap();
        assert!(fresh.is_current());
    }

    #[test]
    fn gate_is_consistent_under_concurrent_admission() {
        let gate = QueryGate::default();
        gate.new_epoch();
        let threads: Vec<_> = (1..=64u32)
            .map(|generation| {
                let gate = gate.clone();
                std::thread::spawn(move || gate.admit(generation))
            })
            .collect();
        let tickets: Vec<Ticket> = threads
            .into_iter()
            .filter_map(|thread| thread.join().unwrap())
            .collect();
        let current: Vec<&Ticket> = tickets
            .iter()
            .filter(|ticket| ticket.is_current())
            .collect();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].generation(), 64);
    }
}
