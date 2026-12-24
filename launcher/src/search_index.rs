//! Zero-dependency Hanzi → Pinyin static table (`assets/pinyin.bin`, generated
//! from Unicode Unihan `kMandarin` + `kXHC1983` + `kHanyuPinyin` under
//! `UNICODE-LICENSE.txt`), syllable-prefix DP matcher (full pinyin, initials,
//! mixed full+initials, polyphones, T9 9-key, English normalized, multi-word
//! space AND), and Store direct-resolve parser (`gizlet.io/<id>`,
//! `github.com/<owner>/<repo>`, `<owner>/<repo>`).

use std::sync::OnceLock;

const PINYIN_BIN: &[u8] = include_bytes!("../assets/pinyin.bin");
const CJK_START: u32 = 0x4E00;
const CJK_END: u32 = 0x9FFF;
const CJK_COUNT: usize = (CJK_END - CJK_START + 1) as usize;

/// Compact zero-copy parsed view of `assets/pinyin.bin`.
pub struct PinyinTable {
    syllables: Vec<&'static str>,
    syllables_t9: Vec<String>,
    /// `0xFFFF` = none, `< 0x8000` = single syllable index, `>= 0x8000` = polyphone pool offset.
    main: Vec<u16>,
    /// Polyphone pool: `[count, id0, id1, ...]`.
    poly: Vec<u16>,
}

static PINYIN_TABLE: OnceLock<PinyinTable> = OnceLock::new();

impl PinyinTable {
    pub fn global() -> &'static Self {
        PINYIN_TABLE.get_or_init(|| Self::parse(PINYIN_BIN).expect("embedded assets/pinyin.bin is valid"))
    }

    fn parse(bytes: &'static [u8]) -> Option<Self> {
        if bytes.len() < 12 || &bytes[0..4] != b"GZPY" {
            return None;
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != 1 {
            return None;
        }
        let syl_count = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
        let poly_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let mut pos = 12usize;
        let mut syllables = Vec::with_capacity(syl_count);
        let mut syllables_t9 = Vec::with_capacity(syl_count);
        for _ in 0..syl_count {
            let len = *bytes.get(pos)? as usize;
            pos += 1;
            let raw = bytes.get(pos..pos + len)?;
            pos += len;
            let s = std::str::from_utf8(raw).ok()?;
            syllables.push(s);
            syllables_t9.push(to_t9(s));
        }
        let main_bytes = CJK_COUNT * 2;
        let main_raw = bytes.get(pos..pos + main_bytes)?;
        pos += main_bytes;
        let mut main = Vec::with_capacity(CJK_COUNT);
        for chunk in main_raw.chunks_exact(2) {
            main.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let poly_bytes = poly_len * 2;
        let poly_raw = bytes.get(pos..pos + poly_bytes)?;
        let mut poly = Vec::with_capacity(poly_len);
        for chunk in poly_raw.chunks_exact(2) {
            poly.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        Some(Self { syllables, syllables_t9, main, poly })
    }

    /// Returns up to 4 syllable IDs for a CJK Unified Ideograph (`U+4E00..=U+9FFF`).
    #[inline]
    pub fn reading_ids(&self, ch: char) -> (&[u16], Option<u16>) {
        let cp = ch as u32;
        if !(CJK_START..=CJK_END).contains(&cp) {
            return (&[], None);
        }
        let val = self.main[(cp - CJK_START) as usize];
        if val == 0xFFFF {
            (&[], None)
        } else if val < 0x8000 {
            (&[], Some(val))
        } else {
            let off = (val & 0x7FFF) as usize;
            if let Some(&cnt) = self.poly.get(off) {
                let end = off + 1 + cnt as usize;
                if end <= self.poly.len() {
                    return (&self.poly[off + 1..end], None);
                }
            }
            (&[], None)
        }
    }

    /// Collects the ASCII Mandarin readings for `ch` into `out` (up to 4 readings).
    #[cfg(test)]
    pub fn readings(&self, ch: char) -> Vec<&'static str> {
        let (slice, single) = self.reading_ids(ch);
        if let Some(id) = single {
            return self.syllables.get(id as usize).copied().into_iter().collect();
        }
        slice.iter().filter_map(|&id| self.syllables.get(id as usize).copied()).collect()
    }

    #[inline]
    pub fn syllable(&self, id: u16) -> &'static str {
        self.syllables.get(id as usize).copied().unwrap_or("")
    }

    #[inline]
    pub fn syllable_t9(&self, id: u16) -> &str {
        self.syllables_t9.get(id as usize).map_or("", String::as_str)
    }

    /// Primary A–Z index letter for an item's display name (English first letter,
    /// Hanzi primary Mandarin initial, or `'#'` for digits/symbols).
    pub fn initial_letter(&self, name: &str) -> char {
        for ch in name.chars() {
            if ch.is_ascii_alphabetic() {
                return ch.to_ascii_uppercase();
            }
            let (slice, single) = self.reading_ids(ch);
            let first_id = single.or_else(|| slice.first().copied());
            if let Some(id) = first_id {
                if let Some(b) = self.syllable(id).bytes().next() {
                    if b.is_ascii_alphabetic() {
                        return (b as char).to_ascii_uppercase();
                    }
                }
            }
            if ch.is_ascii_digit() {
                return '#';
            }
        }
        '#'
    }
}

/// Converts ASCII letters/digits into T9 keypad digits (`2=abc .. 9=wxyz`).
pub fn to_t9(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let ch = match b.to_ascii_lowercase() {
            b'a'..=b'c' => '2',
            b'd'..=b'f' => '3',
            b'g'..=b'i' => '4',
            b'j'..=b'l' => '5',
            b'm'..=b'o' => '6',
            b'p'..=b's' => '7',
            b't'..=b'v' => '8',
            b'w'..=b'z' => '9',
            b'0'..=b'9' => b as char,
            _ => continue,
        };
        out.push(ch);
    }
    out
}

/// Strips punctuation and spaces, lowercasing ASCII alphanumerics (`"GTA: San Andreas"` -> `"gtasanandreas"`).
fn norm_ascii(s: &str) -> String {
    s.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect()
}

/// Compact per-Hanzi entry referencing static `PinyinTable` syllable IDs.
#[derive(Clone, Copy, Debug)]
enum HanziReadings {
    Single(u16),
    /// `(offset_into_poly_slice, len)` inside `PinyinTable::poly`.
    Poly(u16, u8),
}

impl HanziReadings {
    #[inline]
    fn iter<'a>(self, table: &'a PinyinTable) -> &'a [u16] {
        match self {
            Self::Single(_) => &[],
            Self::Poly(off, len) => {
                let s = off as usize;
                &table.poly[s..s + len as usize]
            }
        }
    }
}

/// Compact pre-indexed searchable representation of one installed app or Store summary.
#[derive(Clone, Debug)]
pub struct SearchEntry {
    pub id_lower: String,
    pub repo_lower: String,
    pub letter: char,
    names_lower: Vec<String>,
    en_words: Vec<String>,
    en_compact: Vec<String>,
    meta_tokens: Vec<String>,
    /// One sequence of Hanzi readings per name that contains CJK characters.
    cjk_seqs: Vec<Vec<HanziReadings>>,
    t9_id: String,
    t9_words: Vec<String>,
}

impl SearchEntry {
    pub fn build<'a>(
        id: &str,
        repo: &str,
        primary_name: &str,
        all_names: impl IntoIterator<Item = &'a str>,
        meta_terms: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let table = PinyinTable::global();
        let id_lower = id.trim().to_ascii_lowercase();
        let repo_lower = repo.trim().to_ascii_lowercase();
        let letter = table.initial_letter(primary_name);

        let mut names_lower = Vec::new();
        let mut en_words = Vec::new();
        let mut en_compact = Vec::new();
        let mut cjk_seqs = Vec::new();

        let mut push_name = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let lower = trimmed.to_lowercase();
            if names_lower.contains(&lower) {
                return;
            }
            let compact = norm_ascii(trimmed);
            if !compact.is_empty() && !en_compact.contains(&compact) {
                en_compact.push(compact);
            }
            for w in lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
                let ws = w.to_string();
                if !en_words.contains(&ws) {
                    en_words.push(ws);
                }
            }
            let mut seq = Vec::new();
            for ch in trimmed.chars() {
                let cp = ch as u32;
                if (CJK_START..=CJK_END).contains(&cp) {
                    let val = table.main[(cp - CJK_START) as usize];
                    if val != 0xFFFF {
                        if val < 0x8000 {
                            seq.push(HanziReadings::Single(val));
                        } else {
                            let off = (val & 0x7FFF) as usize;
                            if let Some(&cnt) = table.poly.get(off) {
                                if off + 1 + cnt as usize <= table.poly.len() {
                                    seq.push(HanziReadings::Poly((off + 1) as u16, cnt.min(4) as u8));
                                }
                            }
                        }
                    }
                }
            }
            if !seq.is_empty() {
                cjk_seqs.push(seq);
            }
            names_lower.push(lower);
        };

        push_name(primary_name);
        for n in all_names {
            push_name(n);
        }

        let mut meta_tokens = Vec::new();
        for term in meta_terms {
            for tok in term
                .to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|t| !t.is_empty())
            {
                let s = tok.to_string();
                if !meta_tokens.contains(&s) {
                    meta_tokens.push(s);
                }
            }
        }

        let t9_id = to_t9(&id_lower);
        let mut t9_words: Vec<String> = en_words.iter().map(|w| to_t9(w)).filter(|w| !w.is_empty()).collect();
        t9_words.sort();
        t9_words.dedup();

        Self {
            id_lower,
            repo_lower,
            letter,
            names_lower,
            en_words,
            en_compact,
            meta_tokens,
            cjk_seqs,
            t9_id,
            t9_words,
        }
    }
}

/// Match quality category for display and tie-breaking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    ExactId,
    Hanzi,
    English,
    PinyinInitials,
    PinyinFull,
    PinyinMixed,
    Polyphone,
    T9,
    PlatformTag,
    Repo,
}

/// Ranking score for a query match (smaller `tier` ranks higher).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchScore {
    /// `0` = exact ID/repo, `1` = head prefix, `2` = word/mid-title match, `3` = platform/tag/repo substring.
    pub tier: u8,
    pub kind: MatchKind,
}

#[derive(Clone, Copy)]
struct SylOutcome {
    used_initial: bool,
    used_full: bool,
    used_poly: bool,
}

/// Memoized syllable-prefix DP starting at `start_char` of `seq`.
fn match_syllables_from(
    table: &PinyinTable,
    seq: &[HanziReadings],
    start_char: usize,
    query: &str,
    is_t9: bool,
) -> Option<MatchKind> {
    let q_bytes = query.as_bytes();
    let q_len = q_bytes.len();
    let n = seq.len();
    if q_len == 0 || start_char >= n || q_len > 64 {
        return None;
    }
    let rem_chars = n - start_char;
    // Flat visited table indexed by `(ci - start_char) * (q_len + 1) + qi`.
    let stride = q_len + 1;
    let mut failed = vec![false; rem_chars * stride];

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        table: &PinyinTable,
        seq: &[HanziReadings],
        start_char: usize,
        ci: usize,
        qi: usize,
        query: &str,
        is_t9: bool,
        used_initial: bool,
        used_full: bool,
        used_poly: bool,
        stride: usize,
        failed: &mut [bool],
    ) -> Option<SylOutcome> {
        if qi == query.len() {
            return Some(SylOutcome { used_initial, used_full, used_poly });
        }
        if ci >= seq.len() {
            return None;
        }
        let slot = (ci - start_char) * stride + qi;
        if failed[slot] {
            return None;
        }
        let rem = &query[qi..];
        let mut single_buf = [0u16; 1];
        let ids: &[u16] = match seq[ci] {
            HanziReadings::Single(id) => {
                single_buf[0] = id;
                &single_buf
            }
            HanziReadings::Poly(..) => seq[ci].iter(table),
        };
        for (ri, &id) in ids.iter().enumerate() {
            let s = if is_t9 { table.syllable_t9(id) } else { table.syllable(id) };
            if s.is_empty() {
                continue;
            }
            let poly = used_poly || ri > 0;
            // 1) Consume full syllable.
            if rem.starts_with(s) {
                if let Some(out) = dfs(
                    table,
                    seq,
                    start_char,
                    ci + 1,
                    qi + s.len(),
                    query,
                    is_t9,
                    used_initial,
                    true,
                    poly,
                    stride,
                    failed,
                ) {
                    return Some(out);
                }
            }
            // 2) Prefix of syllable consuming the remainder of the query token.
            if s.starts_with(rem) {
                return Some(SylOutcome {
                    used_initial: used_initial || (!used_full && rem.len() == 1),
                    used_full: used_full || rem.len() > 1,
                    used_poly: poly,
                });
            }
            // 3) Single initial letter.
            if rem.as_bytes()[0] == s.as_bytes()[0] {
                if let Some(out) = dfs(
                    table,
                    seq,
                    start_char,
                    ci + 1,
                    qi + 1,
                    query,
                    is_t9,
                    true,
                    used_full,
                    poly,
                    stride,
                    failed,
                ) {
                    return Some(out);
                }
            }
        }
        failed[slot] = true;
        None
    }

    let out = dfs(table, seq, start_char, start_char, 0, query, is_t9, false, false, false, stride, &mut failed)?;
    if is_t9 {
        return Some(MatchKind::T9);
    }
    let kind = if out.used_poly {
        MatchKind::Polyphone
    } else if out.used_initial && out.used_full {
        MatchKind::PinyinMixed
    } else if out.used_initial {
        MatchKind::PinyinInitials
    } else {
        MatchKind::PinyinFull
    };
    Some(kind)
}

fn match_single_token(table: &PinyinTable, entry: &SearchEntry, token: &str, is_t9: bool) -> Option<MatchScore> {
    if is_t9 {
        let t: String = token.chars().filter(char::is_ascii_digit).collect();
        if t.is_empty() {
            return None;
        }
        if entry.t9_id.starts_with(&t) {
            return Some(MatchScore { tier: 1, kind: MatchKind::T9 });
        }
        if entry.t9_words.iter().any(|w| w.starts_with(&t)) {
            return Some(MatchScore { tier: 1, kind: MatchKind::T9 });
        }
        for seq in &entry.cjk_seqs {
            for start in 0..seq.len() {
                if match_syllables_from(table, seq, start, &t, true).is_some() {
                    return Some(MatchScore { tier: if start == 0 { 1 } else { 2 }, kind: MatchKind::T9 });
                }
            }
        }
        return None;
    }

    let t = token.to_lowercase();
    if t.is_empty() {
        return None;
    }
    // 1. Exact ID or repo match (or short id suffix after last dot, e.g. `overeaten` for `io.gizlet.overeaten`).
    let short_id = entry.id_lower.rsplit('.').next().unwrap_or(&entry.id_lower);
    if entry.id_lower == t || short_id == t || entry.repo_lower == t {
        return Some(MatchScore { tier: 0, kind: MatchKind::ExactId });
    }
    // 2. Literal localized name substring (Hanzi or English).
    for name in &entry.names_lower {
        if name.starts_with(&t) {
            let kind = if t.is_ascii() { MatchKind::English } else { MatchKind::Hanzi };
            return Some(MatchScore { tier: 1, kind });
        }
        if name.contains(&t) {
            let kind = if t.is_ascii() { MatchKind::English } else { MatchKind::Hanzi };
            return Some(MatchScore { tier: 2, kind });
        }
    }
    // 3. English word prefix or compact normalized match (`gtasa` -> `GTA: San Andreas`).
    if entry.en_words.first().is_some_and(|w| w.starts_with(&t)) {
        return Some(MatchScore { tier: 1, kind: MatchKind::English });
    }
    if entry.en_words.iter().any(|w| w.starts_with(&t)) {
        return Some(MatchScore { tier: 2, kind: MatchKind::English });
    }
    let t_norm = norm_ascii(&t);
    if t_norm.len() >= 2 {
        for compact in &entry.en_compact {
            if compact.starts_with(&t_norm) {
                return Some(MatchScore { tier: 1, kind: MatchKind::English });
            }
            if compact.contains(&t_norm) {
                return Some(MatchScore { tier: 2, kind: MatchKind::English });
            }
        }
    }
    // 4. Syllable-prefix DP (full pinyin / initials / mixed / polyphones).
    if t.bytes().all(|b| b.is_ascii_alphabetic()) {
        for seq in &entry.cjk_seqs {
            for start in 0..seq.len() {
                if let Some(kind) = match_syllables_from(table, seq, start, &t, false) {
                    return Some(MatchScore { tier: if start == 0 { 1 } else { 2 }, kind });
                }
            }
        }
    }
    // 5. Platform / tags / ID / repo substrings.
    if entry.meta_tokens.iter().any(|mt| mt == &t || mt.starts_with(&t)) {
        return Some(MatchScore { tier: 3, kind: MatchKind::PlatformTag });
    }
    if entry.id_lower.contains(&t) || entry.repo_lower.contains(&t) {
        return Some(MatchScore { tier: 3, kind: MatchKind::Repo });
    }
    if entry.meta_tokens.iter().any(|mt| mt.contains(&t)) {
        return Some(MatchScore { tier: 3, kind: MatchKind::PlatformTag });
    }
    None
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| s.get(prefix.len()..))
        .flatten()
}

fn strip_url_scheme_and_www(raw: &str) -> &str {
    let s = raw.trim();
    let s = strip_ascii_prefix(s, "https://")
        .or_else(|| strip_ascii_prefix(s, "http://"))
        .unwrap_or(s);
    strip_ascii_prefix(s, "www.").unwrap_or(s)
}

fn strip_gizlet_host(s: &str) -> Option<&str> {
    strip_ascii_prefix(s, "gizlet.io/").or_else(|| strip_ascii_prefix(s, "gizlet.cc/"))
}

/// Strips optional URL scheme and Store prefix so `github.com/gizlet/overeaten`,
/// `gizlet.io/overeaten`, and China mirror `gizlet.cc/overeaten` still filter local
/// catalog rows cleanly.
pub fn strip_store_prefix(raw: &str) -> &str {
    let s = strip_url_scheme_and_www(raw);
    if let Some(rest) = strip_ascii_prefix(s, "github.com/") {
        return rest;
    }
    if let Some(rest) = strip_gizlet_host(s) {
        return strip_ascii_prefix(rest, "github.com/").unwrap_or(rest);
    }
    s
}

/// Matches a multi-word space-separated query against `entry` (all tokens AND).
pub fn match_entry(entry: &SearchEntry, raw_query: &str, is_t9: bool) -> Option<MatchScore> {
    let cleaned = if is_t9 { raw_query.trim() } else { strip_store_prefix(raw_query) };
    if cleaned.is_empty() {
        return None;
    }
    let table = PinyinTable::global();
    let mut worst_tier = 0u8;
    let mut first_kind = None;
    let mut any = false;
    for tok in cleaned.split_whitespace() {
        let score = match_single_token(table, entry, tok, is_t9)?;
        any = true;
        worst_tier = worst_tier.max(score.tier);
        if first_kind.is_none() {
            first_kind = Some(score.kind);
        }
    }
    any.then_some(MatchScore { tier: worst_tier, kind: first_kind.unwrap_or(MatchKind::English) })
}

/// Prefix mode for the Store right-drawer live search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SearchPrefixMode {
    #[default]
    Auto,
    Gizlet,
    Github,
}

impl SearchPrefixMode {
    pub const ALL: [SearchPrefixMode; 3] = [Self::Auto, Self::Gizlet, Self::Github];

    pub fn step(self, delta: i32) -> Self {
        let idx = Self::ALL.iter().position(|&m| m == self).unwrap_or(0) as i32;
        Self::ALL[(idx + delta).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectResolveKind {
    Github,
    Gizlet,
    ExactId,
}

/// Pinned row-0 direct-resolve target shown in Store · All live search when
/// the user enters a Gizlet short ID, `gizlet.io/...`, `github.com/owner/repo`,
/// or `owner/repo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreDirectTarget {
    pub kind: DirectResolveKind,
    /// Display address such as `github.com/gizlet/openrunic` or `gizlet.io/overeaten`.
    pub display_url: String,
    /// Normalized link passed to `Store::resolve()`.
    pub resolve_link: String,
    /// True when the input is syntactically complete enough to resolve immediately.
    pub ready: bool,
    /// Index into the current Store catalog if an exact match is already loaded.
    pub matched_index: Option<usize>,
}

fn valid_slug_part(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn canonical_github_repo(raw: &str) -> &str {
    let s = strip_url_scheme_and_www(raw);
    let s = strip_ascii_prefix(s, "github.com/").unwrap_or(s);
    s.trim_matches('/')
}

/// Parses a Store search input for direct Gizlet ID / GitHub repository lookup.
pub fn parse_store_direct(
    raw_query: &str,
    prefix: SearchPrefixMode,
    catalog_ids_and_repos: &[(&str, &str)],
    matched_count: usize,
) -> Option<StoreDirectTarget> {
    let raw = raw_query.trim();
    if raw.is_empty() || raw.contains(char::is_whitespace) {
        return None;
    }
    let cleaned = strip_url_scheme_and_www(raw);
    let lower = cleaned.to_ascii_lowercase();

    let github_path = strip_ascii_prefix(cleaned, "github.com/");
    let gizlet_path = strip_gizlet_host(cleaned);
    let looks_github_url = github_path.is_some();
    let looks_gizlet_url = gizlet_path.is_some();
    let looks_owner_repo = !looks_gizlet_url && {
        let mut parts = cleaned.split('/');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(o), Some(r), None) => valid_slug_part(o) && valid_slug_part(r),
            _ => false,
        }
    };

    if looks_github_url
        || (prefix == SearchPrefixMode::Github && !looks_gizlet_url)
        || (prefix == SearchPrefixMode::Auto && looks_owner_repo)
    {
        let path = github_path.unwrap_or(cleaned).trim_matches('/');
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let has_repo = parts.len() >= 2 && valid_slug_part(parts[0]) && valid_slug_part(parts[1]);
        let normalized = if has_repo { format!("{}/{}", parts[0], parts[1]) } else { path.to_string() };
        let matched_index = has_repo
            .then(|| {
                catalog_ids_and_repos
                    .iter()
                    .position(|(_, repo)| canonical_github_repo(repo).eq_ignore_ascii_case(&normalized))
            })
            .flatten();
        return Some(StoreDirectTarget {
            kind: DirectResolveKind::Github,
            display_url: format!("github.com/{normalized}"),
            resolve_link: format!("https://github.com/{normalized}"),
            ready: has_repo,
            matched_index,
        });
    }

    if prefix == SearchPrefixMode::Gizlet || looks_gizlet_url {
        let slug = gizlet_path.unwrap_or(cleaned).trim_matches('/');
        let ready = !slug.is_empty() && slug.split('/').all(valid_slug_part);
        let matched_index = ready
            .then(|| {
                catalog_ids_and_repos
                    .iter()
                    .position(|(id, repo)| {
                        let short = id.rsplit('.').next().unwrap_or(id);
                        let hosted_slug =
                            strip_ascii_prefix(repo, "gizlet.io/").map(|r| r.trim_matches('/'));
                        id.eq_ignore_ascii_case(slug)
                            || short.eq_ignore_ascii_case(slug)
                            || repo.eq_ignore_ascii_case(slug)
                            || hosted_slug.is_some_and(|r| r.eq_ignore_ascii_case(slug))
                    })
                    .or_else(|| {
                        catalog_ids_and_repos
                            .iter()
                            .position(|(_, repo)| canonical_github_repo(repo).eq_ignore_ascii_case(slug))
                    })
            })
            .flatten();
        return Some(StoreDirectTarget {
            kind: DirectResolveKind::Gizlet,
            display_url: format!("gizlet.io/{slug}"),
            resolve_link: format!("gizlet.io/{}", slug.to_ascii_lowercase()),
            ready,
            matched_index,
        });
    }

    // Auto mode: exact catalog ID match.
    if let Some(idx) = catalog_ids_and_repos.iter().position(|(id, _)| {
        let short = id.rsplit('.').next().unwrap_or(id);
        id.eq_ignore_ascii_case(&lower) || short.eq_ignore_ascii_case(&lower)
    }) {
        let (id, _) = catalog_ids_and_repos[idx];
        let short = id.rsplit('.').next().unwrap_or(id);
        return Some(StoreDirectTarget {
            kind: DirectResolveKind::ExactId,
            display_url: format!("gizlet.io/{short}"),
            resolve_link: format!("gizlet.io/{}", short.to_ascii_lowercase()),
            ready: true,
            matched_index: Some(idx),
        });
    }

    // Auto mode fallback: when 0 catalog rows match a valid ASCII slug, still offer direct gizlet.io lookup.
    if matched_count == 0 && lower.len() >= 2 && valid_slug_part(&lower) {
        return Some(StoreDirectTarget {
            kind: DirectResolveKind::Gizlet,
            display_url: format!("gizlet.io/{lower}"),
            resolve_link: format!("gizlet.io/{lower}"),
            ready: true,
            matched_index: None,
        });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_pinyin_table_parses_and_covers_polyphones() {
        let t = PinyinTable::global();
        assert_eq!(t.readings('自'), vec!["zi"]);
        assert_eq!(t.readings('助'), vec!["zhu"]);
        assert!(t.readings('重').contains(&"zhong"));
        assert!(t.readings('重').contains(&"chong"));
        assert!(t.readings('绿').contains(&"lv"));
        assert!(t.readings('绿').contains(&"lu"));
        assert_eq!(t.initial_letter("自助大胃王"), 'Z');
        assert_eq!(t.initial_letter("Overeaten"), 'O');
        assert_eq!(t.initial_letter("1942"), '#');
    }

    #[test]
    fn matches_initials_full_mixed_polyphone_mid_title_english_and_multiword() {
        let overeaten = SearchEntry::build("io.gizlet.overeaten", "gizlet/overeaten", "自助大胃王", ["Overeaten"], ["native", "街机"]);
        let emerald = SearchEntry::build("io.gizlet.gba-emerald", "gizlet/roms-gba", "宝可梦 绿宝石", ["Pokemon Emerald"], ["gba", "rpg"]);
        let metalmax = SearchEntry::build("io.gizlet.metalmax", "gizlet/roms-nes", "重装机兵", ["Metal Max"], ["nes", "rpg"]);
        let gtasa = SearchEntry::build("io.gizlet.gtasa", "gizlet/ports", "GTA: 圣安地列斯", ["GTA: San Andreas"], ["port", "action"]);

        assert_eq!(match_entry(&overeaten, "zzd", false).map(|m| m.kind), Some(MatchKind::PinyinInitials));
        assert_eq!(match_entry(&overeaten, "zizhu", false).map(|m| m.kind), Some(MatchKind::PinyinFull));
        assert_eq!(match_entry(&overeaten, "zizdww", false).map(|m| m.kind), Some(MatchKind::PinyinMixed));
        assert_eq!(match_entry(&overeaten, "overeaten", false).map(|m| m.tier), Some(0));

        // Mid-title initials (`lbs` -> 绿宝石) and full pinyin prefix (`baokem`)
        let lbs = match_entry(&emerald, "lbs", false).expect("lbs matches 绿宝石");
        assert_eq!(lbs.tier, 2);
        let baokem = match_entry(&emerald, "baokem", false).expect("baokem matches 宝可梦");
        assert_eq!(baokem.tier, 1);
        assert_eq!(baokem.kind, MatchKind::PinyinFull);

        // Multi-word AND (`gba rpg`)
        assert!(match_entry(&emerald, "gba rpg", false).is_some());
        assert!(match_entry(&overeaten, "gba rpg", false).is_none());

        // Polyphone (`zzjb` and `czjb` both match 重装机兵)
        assert!(match_entry(&metalmax, "zzjb", false).is_some());
        assert_eq!(match_entry(&metalmax, "czjb", false).map(|m| m.kind), Some(MatchKind::Polyphone));

        // Normalized English (`gtasan` matches `GTA: San Andreas`, `gtasa` hits short ID)
        assert_eq!(match_entry(&gtasa, "gtasan", false).map(|m| m.kind), Some(MatchKind::English));
        assert_eq!(match_entry(&gtasa, "gtasa", false).map(|m| m.kind), Some(MatchKind::ExactId));

        // T9 9-key (`993` -> zzd -> 自助大胃王; `482` -> gta -> GTA)
        assert_eq!(match_entry(&overeaten, "993", true).map(|m| m.kind), Some(MatchKind::T9));
        assert_eq!(match_entry(&gtasa, "482", true).map(|m| m.kind), Some(MatchKind::T9));
    }

    #[test]
    fn parses_store_direct_targets_for_github_and_gizlet_ids() {
        let catalog = [
            ("io.gizlet.overeaten", "github.com/gizlet/overeaten"),
            ("io.gizlet.openrunic", "github.com/gizlet/openrunic"),
        ];

        // Exact short ID match
        let hit = parse_store_direct("overeaten", SearchPrefixMode::Auto, &catalog, 1).unwrap();
        assert_eq!(hit.kind, DirectResolveKind::ExactId);
        assert_eq!(hit.matched_index, Some(0));
        assert_eq!(hit.resolve_link, "gizlet.io/overeaten");

        // GitHub owner/repo path matches production `github.com/owner/repo` catalog keys
        let gh = parse_store_direct("gizlet/openrunic", SearchPrefixMode::Auto, &catalog, 1).unwrap();
        assert_eq!(gh.kind, DirectResolveKind::Github);
        assert_eq!(gh.matched_index, Some(1));
        assert_eq!(gh.resolve_link, "https://github.com/gizlet/openrunic");
        assert!(gh.ready);

        // Full github.com/owner/repo URL also matches cached production catalog keys
        let gh_full = parse_store_direct("https://github.com/GIZLET/OpenRunic", SearchPrefixMode::Auto, &catalog, 1).unwrap();
        assert_eq!(gh_full.kind, DirectResolveKind::Github);
        assert_eq!(gh_full.matched_index, Some(1));
        assert!(gh_full.ready);

        // Unlisted GitHub repo with explicit prefix or owner/repo
        let unlisted = parse_store_direct("idy/pocket-synth", SearchPrefixMode::Github, &catalog, 0).unwrap();
        assert_eq!(unlisted.kind, DirectResolveKind::Github);
        assert_eq!(unlisted.matched_index, None);
        assert_eq!(unlisted.resolve_link, "https://github.com/idy/pocket-synth");
        assert!(unlisted.ready);

        // Unlisted short ID fallback when 0 matches
        let short = parse_store_direct("rocket", SearchPrefixMode::Auto, &catalog, 0).unwrap();
        assert_eq!(short.kind, DirectResolveKind::Gizlet);
        assert_eq!(short.resolve_link, "gizlet.io/rocket");
        assert!(short.ready);

        // Explicit Gizlet prefix honors hosted gizlet `owner/slug` paths instead of forcing GitHub
        let hosted = parse_store_direct("idy/rocket-snail", SearchPrefixMode::Gizlet, &catalog, 0).unwrap();
        assert_eq!(hosted.kind, DirectResolveKind::Gizlet);
        assert_eq!(hosted.display_url, "gizlet.io/idy/rocket-snail");
        assert_eq!(hosted.resolve_link, "gizlet.io/idy/rocket-snail");
        assert!(hosted.ready);

        // Partial GitHub prefix stays visible with ready = false until owner/repo is complete
        let partial = parse_store_direct("gizlet", SearchPrefixMode::Github, &catalog, 1).unwrap();
        assert_eq!(partial.kind, DirectResolveKind::Github);
        assert!(!partial.ready);
        assert_eq!(partial.display_url, "github.com/gizlet");
    }

    #[test]
    fn parses_gizlet_cc_mirror_links_and_strips_mirror_prefix() {
        let catalog = [
            ("io.gizlet.overeaten", "github.com/gizlet/overeaten"),
            ("io.gizlet.rocket", "gizlet.io/idy/rocket-snail"),
        ];

        // Bare gizlet.cc/<slug> must NOT be misparsed as GitHub owner/repo
        let bare = parse_store_direct("gizlet.cc/rocket-unlisted", SearchPrefixMode::Auto, &catalog, 0).unwrap();
        assert_eq!(bare.kind, DirectResolveKind::Gizlet);
        assert_eq!(bare.display_url, "gizlet.io/rocket-unlisted");
        assert_eq!(bare.resolve_link, "gizlet.io/rocket-unlisted");
        assert!(bare.ready);
        assert_eq!(bare.matched_index, None);

        // Matched short ID via gizlet.cc/<slug> and https://gizlet.cc/<slug>
        for input in ["gizlet.cc/overeaten", "https://gizlet.cc/overeaten", "http://GIZLET.CC/Overeaten/"] {
            let hit = parse_store_direct(input, SearchPrefixMode::Auto, &catalog, 1).unwrap();
            assert_eq!(hit.kind, DirectResolveKind::Gizlet, "{input}");
            assert_eq!(hit.resolve_link, "gizlet.io/overeaten", "{input}");
            assert_eq!(hit.matched_index, Some(0), "{input}");
            assert!(hit.ready, "{input}");
        }

        // Hosted owner/repo via https://www.gizlet.cc/<owner>/<repo> matches hosted catalog entry
        let hosted = parse_store_direct("https://www.gizlet.cc/idy/rocket-snail", SearchPrefixMode::Auto, &catalog, 0).unwrap();
        assert_eq!(hosted.kind, DirectResolveKind::Gizlet);
        assert_eq!(hosted.display_url, "gizlet.io/idy/rocket-snail");
        assert_eq!(hosted.resolve_link, "gizlet.io/idy/rocket-snail");
        assert_eq!(hosted.matched_index, Some(1));
        assert!(hosted.ready);

        // Mixed-case URL and explicit Github/Gizlet prefix modes still normalize cleanly
        for mode in [SearchPrefixMode::Auto, SearchPrefixMode::Gizlet, SearchPrefixMode::Github] {
            let mirror = parse_store_direct("Https://Www.Gizlet.CC/Idy/Pocket-Synth/", mode, &catalog, 0).unwrap();
            assert_eq!(mirror.kind, DirectResolveKind::Gizlet, "{mode:?}");
            assert_eq!(mirror.display_url, "gizlet.io/Idy/Pocket-Synth", "{mode:?}");
            assert_eq!(mirror.resolve_link, "gizlet.io/idy/pocket-synth", "{mode:?}");
            assert!(mirror.ready, "{mode:?}");
        }

        // Incomplete trailing slash stays not ready and matches nothing
        let empty = parse_store_direct("https://gizlet.cc/", SearchPrefixMode::Auto, &catalog, 0).unwrap();
        assert_eq!(empty.kind, DirectResolveKind::Gizlet);
        assert!(!empty.ready);
        assert_eq!(empty.matched_index, None);

        // strip_store_prefix strips gizlet.cc/ (and nested github.com/) for local catalog filtering
        assert_eq!(strip_store_prefix("gizlet.cc/overeaten"), "overeaten");
        assert_eq!(strip_store_prefix("https://www.gizlet.cc/idy/rocket-snail"), "idy/rocket-snail");
        assert_eq!(strip_store_prefix("https://gizlet.cc/github.com/gizlet/overeaten"), "gizlet/overeaten");

        // Multi-byte UTF-8 input never panics on ASCII prefix stripping
        assert_eq!(parse_store_direct("你好世界/测试", SearchPrefixMode::Auto, &catalog, 0), None);
        assert_eq!(strip_store_prefix("你好世界/测试"), "你好世界/测试");
    }
}
