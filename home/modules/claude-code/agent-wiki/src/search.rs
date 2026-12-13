use crate::index::{COLUMNS, JOIN, Row};
use crate::semantic::{DenseMode, DenseStatus};
use anyhow::{Result, bail};
use chrono::{Local, TimeZone};
use clap::Args;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value};
use serde_json::json;
use std::{io::Write, path::Path, sync::LazyLock};

#[derive(Args, Default)]
pub struct Filters {
    #[arg(long = "type", value_parser = crate::pages::TYPES)]
    pub kind: Option<String>,
    #[arg(long, value_parser = ["open", "done"])]
    pub status: Option<String>,
    #[arg(long)]
    pub project: Option<String>,
    #[arg(long)]
    pub tag: Option<String>,
}
impl Filters {
    fn sql(&self) -> (String, Vec<Value>) {
        let mut sql = String::new();
        let mut params = vec![];
        for (column, value) in [
            ("type", &self.kind),
            ("status", &self.status),
            ("project", &self.project),
        ] {
            if let Some(value) = value {
                sql += &format!(" and fts.{column} = ?");
                params.push(Value::Text(value.clone()));
            }
        }
        if let Some(tag) = &self.tag {
            // A tag is literal text: `_` and `%` are LIKE wildcards, so escape them
            // (and the escape character itself) rather than let `foo_bar` match `fooXbar`.
            sql += " and (' ' || fts.tags || ' ') like ? escape '\\'";
            params.push(Value::Text(format!("% {} %", like_literal(tag))));
        }
        (sql, params)
    }
}

/// `text` as a LIKE pattern that matches only itself, for `escape '\'`.
fn like_literal(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn fts_query(terms: &[String]) -> String {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());
    let mut parts = vec![];
    for term in terms {
        let words: Vec<_> = WORDS.find_iter(term).map(|m| m.as_str()).collect();
        let mut candidates = vec![];
        if words.len() > 1 {
            candidates.push(format!("\"{}\"", words.join(" ")));
        }
        candidates.extend(words.iter().map(|w| format!("\"{w}\"*")));
        candidates.extend(
            words
                .iter()
                .filter_map(|word| particle_stem(word))
                .map(|stem| format!("\"{stem}\"*")),
        );
        for p in candidates {
            if !parts.contains(&p) {
                parts.push(p);
            }
        }
    }
    parts.join(" OR ")
}

fn hangul_syllable(c: char) -> bool {
    matches!(c, '가'..='힣')
}

fn particle_stem(word: &str) -> Option<&str> {
    // Try longer particles first. The original prefix also stays in the
    // query, so matches for the original surface form score on both terms.
    const PARTICLES: &[&str] = &[
        "에서", "으로", "에게", "부터", "까지", "처럼", "보다", "이랑", "하고", "이나", "에는",
        "에도", "은", "는", "이", "가", "을", "를", "의", "에", "로", "도", "만", "과", "와",
    ];
    if !word.chars().all(hangul_syllable) {
        return None;
    }
    let stem = PARTICLES
        .iter()
        .find_map(|suffix| word.strip_suffix(suffix))?;
    (stem.chars().count() >= 2).then_some(stem)
}

const IDENTIFIER_WEIGHTS: (f64, f64) = (2.0, 1.0);
const PROSE_WEIGHTS: (f64, f64) = (4.0, 5.0);

fn rrf_weights(query: &str) -> (f64, f64) {
    // Technical names and paths are common inside Korean prose.
    if query.chars().any(hangul_syllable) {
        return PROSE_WEIGHTS;
    }
    let mut tokens = query.split_whitespace();
    let Some(first) = tokens.next() else {
        return IDENTIFIER_WEIGHTS;
    };
    if (first.is_ascii() && tokens.clone().next().is_none())
        || std::iter::once(first).chain(tokens).any(code_token)
    {
        IDENTIFIER_WEIGHTS
    } else {
        PROSE_WEIGHTS
    }
}

fn code_token(token: &str) -> bool {
    const MARKERS: &[&str] = &[
        "_", "::", "/", "\\", "--", "`", "[", "]", "{", "}", "=", "()", ".rs", ".nix", ".py",
        ".go", ".sql", ".json", ".yaml", ".toml", ".sh",
    ];
    if MARKERS.iter().any(|marker| token.contains(marker)) {
        return true;
    }
    let word = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    word.is_ascii()
        && ((word.bytes().any(|b| b.is_ascii_digit())
            && word.bytes().any(|b| b.is_ascii_alphabetic()))
            || word.as_bytes().windows(2).any(|pair| {
                pair[0].is_ascii_lowercase() && (pair[1].is_ascii_uppercase() || pair[1] == b'-')
            }))
}

pub fn updated(mtime: i64) -> String {
    Local
        .timestamp_opt(
            mtime.div_euclid(1_000_000_000),
            mtime.rem_euclid(1_000_000_000) as u32,
        )
        .single()
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// The section of a page that matches the query best, for a hit's location line.
fn best_section(db: &Connection, path: &str, query: &str) -> Option<(String, i64, i64)> {
    db.query_row(
        "select sections.heading, sections.start_line, sections.end_line
         from sections_fts join sections on sections.id = sections_fts.rowid
         join files on files.id = sections.file_id
         where files.path = ? and sections_fts match ?
           and (select count(*) from sections others where others.file_id = sections.file_id) > 1
         order by bm25(sections_fts, 5, 1), sections.start_line, sections.id limit 1",
        rusqlite::params![path, query],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .ok()
}

fn stale(mtime: i64) -> bool {
    let days = (Local::now().timestamp() - mtime.div_euclid(1_000_000_000)) / 86_400;
    days >= crate::index::STALE_DAYS
}

fn matched_body_snippet(db: &Connection, path: &str, query: &str) -> Result<Option<String>> {
    // The column filter guarantees a body match, even if the best-scoring
    // snippet came from the title or summary or the body has literal brackets.
    Ok(db
        .query_row(
            "select snippet(fts, 7, '[', ']', '…', 16) from fts
             where fts match ? and rowid = (select id from files where path = ?)",
            rusqlite::params![format!("body : ({query})"), path],
            |r| r.get(0),
        )
        .optional()?)
}

fn show(
    out: &mut impl Write,
    root: &Path,
    row: &Row,
    excerpts: &[&str],
    section: Option<(String, i64, i64)>,
    meaning: bool,
) -> std::io::Result<()> {
    let path = format!(
        "{}{}",
        root.join(&row.path).display(),
        if meaning { " (meaning)" } else { "" }
    );
    if !row.blocked.is_empty() {
        return writeln!(out, "{}", row.blocked_line(&path));
    }
    let mut meta = vec![if row.kind.is_empty() {
        "?".into()
    } else {
        row.kind.clone()
    }];
    if !row.status.is_empty() {
        meta.push(row.status.clone());
    }
    meta.push(format!(
        "updated {}{}",
        updated(row.mtime),
        if stale(row.mtime) { ", stale?" } else { "" }
    ));
    if !row.project.is_empty() {
        meta.push(format!("project={}", row.project));
    }
    if !row.tags.is_empty() {
        meta.push(format!(
            "tags={}",
            row.tags.split_whitespace().collect::<Vec<_>>().join(",")
        ));
    }
    if row.backlinks > 0 {
        meta.push(format!("linked by {}", row.backlinks));
    }
    writeln!(out, "{path}\n  {}  ({})", row.title, meta.join("; "))?;
    for excerpt in excerpts.iter().filter(|s| !s.is_empty()) {
        writeln!(
            out,
            "  {}",
            excerpt.split_whitespace().collect::<Vec<_>>().join(" ")
        )?;
    }
    if let Some((heading, start, end)) = section {
        let heading = if heading.is_empty() {
            "(top)"
        } else {
            &heading
        };
        writeln!(out, "  § {heading} (lines {start}-{end})")?;
    }
    Ok(())
}

pub fn bm25(db: &Connection, query: &str, n: i64, filters: &Filters) -> Result<Vec<(Row, String)>> {
    if query.is_empty() {
        return Ok(vec![]);
    }
    let (where_sql, params) = filters.sql();
    let mut args = vec![Value::Text(query.into())];
    args.extend(params);
    args.push(Value::Integer(n));
    let mut stmt = db.prepare(&format!("select {COLUMNS}, snippet(fts, -1, '[', ']', '…', 16) {JOIN} where fts match ?{where_sql} order by {BM25_ORDER}, files.path limit ?"))?;
    let rows = stmt
        .query_map(params_from_iter(args), |r| {
            Ok((Row::read(r)?, r.get::<_, String>(10)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub const CANDIDATES: i64 = 40;
const BM25_ORDER: &str = "bm25(fts, 0,0,0,0,10,5,3,1,3)";

pub struct SearchHit {
    pub row: Row,
    snippet: String,
    section: Option<(String, i64, i64)>,
    pub bm25_rank: Option<usize>,
    pub dense_rank: Option<usize>,
}

impl SearchHit {
    fn score(&self, (bm25_weight, dense_weight): (f64, f64)) -> f64 {
        let (bm25, bm25_denominator) = self
            .bm25_rank
            .map_or((0.0, 1.0), |rank| (bm25_weight, 60.0 + rank as f64));
        let (dense, dense_denominator) = self
            .dense_rank
            .map_or((0.0, 1.0), |rank| (dense_weight, 60.0 + rank as f64));
        let (weight, scale) = if self.row.kind == "history" {
            (9.0, 10.0)
        } else {
            (1.0, 1.0)
        };
        // Divide once so equal rational scores tie, without rounding each term
        // separately (e.g. ranks 4/36 and 6/28 both score 1/24).
        weight * (bm25 * dense_denominator + dense * bm25_denominator)
            / (scale * bm25_denominator * dense_denominator)
    }

    fn via(&self) -> &'static str {
        match (self.bm25_rank, self.dense_rank) {
            (Some(_), Some(_)) => "both",
            (Some(_), None) => "bm25",
            _ => "dense",
        }
    }
}

fn sort_hits(hits: &mut [SearchHit], weights: (f64, f64)) {
    hits.sort_by(|a, b| {
        b.score(weights)
            .total_cmp(&a.score(weights))
            .then_with(|| {
                a.bm25_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.bm25_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| a.row.path.cmp(&b.row.path))
    });
}

fn fuse(
    db: &Connection,
    bm25: Vec<(Row, String)>,
    dense: Vec<crate::semantic::Hit>,
    filters: &Filters,
    weights: (f64, f64),
) -> Result<Vec<SearchHit>> {
    let mut hits: Vec<_> = bm25
        .into_iter()
        .enumerate()
        .map(|(i, (row, snippet))| SearchHit {
            row,
            snippet,
            section: None,
            bm25_rank: Some(i + 1),
            dense_rank: None,
        })
        .collect();
    let (where_sql, params) = filters.sql();
    let mut stmt = db.prepare(&format!(
        "select {COLUMNS} {JOIN} where files.path = ?{where_sql}"
    ))?;
    // Keep the daemon's original ranks after filtering its top 40 candidates.
    for (i, hit) in dense.into_iter().take(CANDIDATES as usize).enumerate() {
        // A malformed id is skipped, keeping the other hits' original ranks.
        let Some(crate::semantic::Resolved { rel: path, section }) =
            crate::semantic::resolve(db, hit)?
        else {
            continue;
        };
        if let Some(existing) = hits.iter_mut().find(|hit| hit.row.path == path) {
            existing.dense_rank.get_or_insert(i + 1);
            continue;
        }
        let mut args = vec![Value::Text(path)];
        args.extend(params.iter().cloned());
        // Resolve current metadata, including blocked flags, from the local index.
        // The daemon's snapshot can lag behind edits and deletions.
        if let Some(row) = stmt
            .query_row(params_from_iter(args), Row::read)
            .optional()?
        {
            hits.push(SearchHit {
                row,
                snippet: String::new(),
                section,
                bm25_rank: None,
                dense_rank: Some(i + 1),
            });
        }
    }
    sort_hits(&mut hits, weights);
    Ok(hits)
}

pub fn ranked(
    db: &Connection,
    query: &str,
    terms: &str,
    n: i64,
    filters: &Filters,
    dense_mode: DenseMode,
) -> Result<(Vec<SearchHit>, DenseStatus)> {
    if n == 0 {
        return Ok((vec![], DenseStatus::Disabled));
    }
    // Preserve large and unlimited SQLite limits when dense is unavailable.
    let mut rows = bm25(
        db,
        query,
        if n < 0 { n } else { n.max(CANDIDATES) },
        filters,
    )?;
    let (dense, status) = crate::semantic::dense_with_status(terms, CANDIDATES, dense_mode);
    if !dense.is_empty() {
        rows.truncate(CANDIDATES as usize);
    }
    // Retain lexical ordering when there are no dense scores to fuse.
    let weights = if dense.is_empty() {
        IDENTIFIER_WEIGHTS
    } else {
        rrf_weights(terms)
    };
    Ok((fuse(db, rows, dense, filters, weights)?, status))
}

pub fn search(
    root: &Path,
    db: &Connection,
    terms: &[String],
    n: i64,
    filters: &Filters,
    no_semantic: bool,
    json: bool,
) -> Result<()> {
    let query = fts_query(terms);
    if query.is_empty() {
        bail!("no search terms");
    }
    let dense_mode = if no_semantic {
        DenseMode::Disabled
    } else {
        DenseMode::Search
    };
    let (rows, dense) = ranked(db, &query, &terms.join(" "), n, filters, dense_mode)?;
    render(
        root,
        db,
        &query,
        SearchOutput::new(rows, dense, n),
        json,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}

struct SearchOutput {
    rows: Vec<SearchHit>,
    dense: DenseStatus,
    lexical: bool,
}

impl SearchOutput {
    fn new(mut rows: Vec<SearchHit>, dense: DenseStatus, n: i64) -> Self {
        // Fusion keeps every BM25 candidate; check before limiting printed hits.
        let lexical = rows.iter().any(|hit| hit.bm25_rank.is_some());
        if n >= 0 {
            rows.truncate(n as usize);
        }
        Self {
            rows,
            dense,
            lexical,
        }
    }
}

fn render(
    root: &Path,
    db: &Connection,
    query: &str,
    results: SearchOutput,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let SearchOutput {
        rows,
        dense,
        lexical,
    } = results;
    if !json {
        if let DenseStatus::Unavailable(reason) = &dense {
            writeln!(
                err,
                "note: dense retrieval unavailable ({reason}); results are BM25 only"
            )?;
        }
        if !lexical && rows.iter().any(|hit| hit.dense_rank.is_some()) {
            writeln!(
                err,
                "note: no keyword match; these results match by meaning only. If none fits, try agent-wiki sessions <terms>."
            )?;
        }
    }
    let json_root = if json {
        Some(root.canonicalize()?)
    } else {
        None
    };
    let mut hits = vec![];
    if rows.is_empty() && !json {
        let total: i64 = db.query_row("select count(*) from files", [], |r| r.get(0))?;
        writeln!(out, "no pages match {query} ({total} pages in the wiki)")?;
    }
    for hit in rows {
        let via = hit.via();
        let section = if !hit.row.blocked.is_empty() {
            None
        } else if hit.bm25_rank.is_some() {
            best_section(db, &hit.row.path, query)
        } else {
            hit.section
        };
        if let Some(root) = &json_root {
            hits.push(json_hit(root, &hit.row, &hit.snippet, section, via));
        } else {
            let snippet = if hit.row.summary.is_empty() {
                hit.snippet
            } else if hit.row.blocked.is_empty() && hit.bm25_rank.is_some() {
                matched_body_snippet(db, &hit.row.path, query)?.unwrap_or_default()
            } else {
                String::new()
            };
            show(
                out,
                root,
                &hit.row,
                &[&hit.row.summary, &snippet],
                section,
                via == "dense",
            )?;
        }
    }
    if json {
        let mut report = json!({"hits": hits, "dense": dense.name(), "lexical": lexical});
        if let DenseStatus::Unavailable(reason) = dense {
            report["dense_error"] = reason.into();
        }
        writeln!(out, "{report}")?;
    }
    Ok(())
}

fn json_hit(
    root: &Path,
    row: &Row,
    snippet: &str,
    section: Option<(String, i64, i64)>,
    via: &str,
) -> serde_json::Value {
    let blocked = !row.blocked.is_empty();
    let section = if blocked {
        None
    } else {
        section.map(crate::semantic::Section::from)
    };
    // A blocked page shows only trusted identifiers and its category: status,
    // project and tags come from the same page the scanner rejected.
    let (status, project, tags) = if blocked {
        ("", "", vec![])
    } else {
        (
            row.status.as_str(),
            row.project.as_str(),
            row.tags.split_whitespace().collect::<Vec<_>>(),
        )
    };
    json!({
        "path": root.join(&row.path),
        "rel": row.path,
        "title": row.display_title(),
        "type": row.kind,
        "status": status,
        "project": project,
        "tags": tags,
        "updated": updated(row.mtime),
        "stale": stale(row.mtime),
        "backlinks": row.backlinks,
        "snippet": if blocked { "" } else { snippet },
        "summary": if blocked { "" } else { &row.summary },
        "section": section,
        "semantic": via == "dense",
        "via": via,
    })
}

pub fn list(root: &Path, db: &Connection, n: i64, filters: &Filters) -> Result<()> {
    let (where_sql, mut params) = filters.sql();
    params.push(Value::Integer(n));
    let mut stmt = db.prepare(&format!(
        "select {COLUMNS} {JOIN} where 1{where_sql} order by files.mtime_ns desc limit ?"
    ))?;
    let rows = stmt
        .query_map(params_from_iter(params), Row::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.is_empty() {
        println!("no pages");
    }
    for row in rows {
        show(&mut std::io::stdout().lock(), root, &row, &[], None, false)?;
    }
    Ok(())
}

pub fn counts(items: impl IntoIterator<Item = String>) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = vec![];
    for item in items {
        if let Some((_, count)) = counts.iter_mut().find(|(key, _)| *key == item) {
            *count += 1;
        } else {
            counts.push((item, 1));
        }
    }
    counts.sort_by_key(|b| std::cmp::Reverse(b.1));
    counts
}

pub fn tag_counts(db: &Connection) -> Result<Vec<(String, usize)>> {
    let tags = db
        .prepare(&format!("select fts.tags {JOIN} where files.blocked = ''"))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(counts(
        tags.iter()
            .flat_map(|s| s.split_whitespace().map(str::to_owned)),
    ))
}

pub fn tags(db: &Connection) -> Result<()> {
    let projects = db
        .prepare(&format!(
            "select fts.project {JOIN} where files.blocked = '' and fts.project != ''"
        ))?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (label, counts) in [("tags", tag_counts(db)?), ("projects", counts(projects))] {
        let text = counts
            .iter()
            .map(|(k, n)| format!("{k} ({n})"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("{label}: {}", if text.is_empty() { "none" } else { &text });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str, bm25_rank: Option<usize>, dense_rank: Option<usize>) -> SearchHit {
        SearchHit {
            row: Row {
                path: format!("pages/{path}.md"),
                kind: path.split('/').next().unwrap().into(),
                status: String::new(),
                title: path.into(),
                project: String::new(),
                tags: String::new(),
                mtime: 0,
                blocked: String::new(),
                backlinks: 0,
                summary: String::new(),
            },
            snippet: String::new(),
            section: None,
            bm25_rank,
            dense_rank,
        }
    }

    #[test]
    fn query_shape_keeps_identifier_weights_and_promotes_dense_only_prose() {
        for query in [
            "sqlite",
            "lookup snake_case",
            "lookup GitConfig",
            "lookup getConfig",
            "lookup IOPS-1876",
            "lookup some-flag",
            "lookup --no-refresh",
            "lookup `symbol`",
            "read /etc/config",
            "read setup.nix",
            "call a::b",
        ] {
            assert_eq!(rrf_weights(query), IDENTIFIER_WEIGHTS, "{query}");
        }
        let bm25 = hit("knowledge/bm25", Some(1), None);
        let dense = hit("knowledge/dense", None, Some(5));
        assert!(bm25.score(IDENTIFIER_WEIGHTS) > dense.score(IDENTIFIER_WEIGHTS));
        for query in [
            "which command reads the cache?",
            "위키에서 무엇을 검색할까?",
            "adjutant /readyz는 무엇을 확인하나",
        ] {
            let weights = rrf_weights(query);
            assert_eq!(weights, PROSE_WEIGHTS, "{query}");
            assert!(dense.score(weights) > bm25.score(weights), "{query}");
        }
    }

    #[test]
    fn particle_expansion_keeps_the_original_prefix_and_phrase() {
        assert_eq!(
            fts_query(&["스키마를 위키에서 차에 SQLite에서".into(), "스키마".into()]),
            "\"스키마를 위키에서 차에 SQLite에서\" OR \"스키마를\"* OR \"위키에서\"* OR \"차에\"* OR \"SQLite에서\"* OR \"스키마\"* OR \"위키\"*"
        );
    }

    #[test]
    fn curated_summary_is_searchable_and_preferred_in_text_output() -> Result<()> {
        let mut wiki = crate::usage::tests::Wiki::new()?;
        wiki.page(
            "pages/knowledge/summary.md",
            "---\ntitle: Cache\nsummary: 복구에는 스냅샷이 필요하다\n---\nIntro.\n# Restore\n[메모] 본문에서 복구한다. Error E123.\n",
        )?;
        for (term, body_match) in [
            ("스냅샷을", None),
            ("Cache", None),
            ("복구는", Some("[복구한다]")),
            ("Error E123", Some("[Error E123]")),
        ] {
            let query = fts_query(&[term.into()]);
            let (rows, dense) = ranked(
                &wiki.index,
                &query,
                term,
                1,
                &Filters::default(),
                DenseMode::Disabled,
            )?;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].row.summary, "복구에는 스냅샷이 필요하다");
            let mut out = vec![];
            render(
                &wiki.root,
                &wiki.index,
                &query,
                SearchOutput::new(rows, dense, 1),
                false,
                &mut out,
                &mut vec![],
            )?;
            let out = String::from_utf8(out)?;
            let after_summary = out
                .split_once("\n  복구에는 스냅샷이 필요하다\n")
                .unwrap()
                .1;
            if let Some(body_match) = body_match {
                assert!(
                    after_summary.lines().next().unwrap().contains(body_match),
                    "{out}"
                );
                assert!(after_summary.contains("\n  § Restore"));
            } else {
                assert!(after_summary.is_empty(), "{out}");
            }
        }
        Ok(())
    }

    #[test]
    fn weighted_reciprocal_ranks_and_history_penalty() {
        let both = hit("knowledge/both", Some(2), Some(5));
        assert!((both.score(IDENTIFIER_WEIGHTS) - (2.0 / 62.0 + 1.0 / 65.0)).abs() < 1e-15);
        assert_eq!(both.via(), "both");
        let bm25 = hit("knowledge/bm25", Some(1), None);
        assert_eq!(bm25.score(IDENTIFIER_WEIGHTS), 2.0 / 61.0);
        assert_eq!(bm25.via(), "bm25");
        let dense = hit("knowledge/dense", None, Some(40));
        assert_eq!(dense.score(IDENTIFIER_WEIGHTS), 1.0 / 100.0);
        assert_eq!(dense.via(), "dense");
        for (bm25, dense) in [(Some(1), None), (None, Some(1)), (Some(1), Some(1))] {
            let history = hit("history/past", bm25, dense);
            assert!(
                (history.score(IDENTIFIER_WEIGHTS)
                    - hit("knowledge/current", bm25, dense).score(IDENTIFIER_WEIGHTS) * 0.9)
                    .abs()
                    < 1e-15
            );
            let mut hits = vec![
                history,
                hit("knowledge/current", bm25.map(|_| 2), dense.map(|_| 2)),
            ];
            sort_hits(&mut hits, IDENTIFIER_WEIGHTS);
            assert_eq!(hits[0].row.kind, "knowledge");
        }
    }

    #[test]
    fn fusion_orders_by_score_then_bm25_rank_then_path() {
        let mut hits = vec![
            hit("knowledge/a", Some(6), Some(28)),
            hit("knowledge/z", Some(4), Some(36)),
            hit("knowledge/dense-z", None, Some(1)),
            hit("knowledge/dense-a", None, Some(1)),
            hit("knowledge/first", Some(1), Some(1)),
        ];
        assert_eq!(
            hits[0].score(IDENTIFIER_WEIGHTS),
            hits[1].score(IDENTIFIER_WEIGHTS)
        );
        sort_hits(&mut hits, IDENTIFIER_WEIGHTS);
        assert_eq!(
            hits.iter()
                .map(|h| h.row.title.as_str())
                .collect::<Vec<_>>(),
            [
                "knowledge/first",
                "knowledge/z",
                "knowledge/a",
                "knowledge/dense-a",
                "knowledge/dense-z"
            ]
        );
    }

    #[test]
    fn json_lexical_uses_filtered_bm25_candidates() -> Result<()> {
        let mut wiki = crate::usage::tests::Wiki::new()?;
        wiki.page(
            "pages/knowledge/cache.md",
            "---\ntitle: Cache\ntags: [cache]\n---\nbody",
        )?;
        wiki.page(
            "pages/knowledge/meaning.md",
            "---\ntitle: Meaning\ntags: [other]\n---\nbody",
        )?;
        for (term, tag, lexical) in [
            ("cache", None, true),
            ("cache", Some("other"), false),
            ("missing", None, false),
        ] {
            let query = fts_query(&[term.into()]);
            let filters = Filters {
                tag: tag.map(String::from),
                ..Filters::default()
            };
            for no_semantic in [false, true] {
                let (rows, dense) = if no_semantic {
                    ranked(&wiki.index, &query, term, 1, &filters, DenseMode::Disabled)?
                } else {
                    (
                        fuse(
                            &wiki.index,
                            bm25(&wiki.index, &query, CANDIDATES, &filters)?,
                            vec![crate::semantic::Hit {
                                path: "knowledge/meaning".into(),
                                section: None,
                            }],
                            &filters,
                            IDENTIFIER_WEIGHTS,
                        )?,
                        DenseStatus::Ok,
                    )
                };
                let mut out = vec![];
                let mut err = vec![];
                render(
                    &wiki.root,
                    &wiki.index,
                    &query,
                    SearchOutput::new(rows, dense, 1),
                    true,
                    &mut out,
                    &mut err,
                )?;
                let report: serde_json::Value = serde_json::from_slice(&out)?;
                assert_eq!(report["lexical"], lexical);
                assert_eq!(report["dense"], if no_semantic { "disabled" } else { "ok" });
                assert_eq!(
                    report["hits"].as_array().unwrap().len(),
                    usize::from(lexical || !no_semantic)
                );
                if !lexical && !no_semantic {
                    assert_eq!(report["hits"][0]["via"], "dense");
                    assert_eq!(report["hits"][0]["semantic"], true);
                }
                assert!(err.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn keyword_miss_note_only_accompanies_printed_dense_hits() -> Result<()> {
        let wiki = crate::usage::tests::Wiki::new()?;
        let note = "note: no keyword match; these results match by meaning only. If none fits, try agent-wiki sessions <terms>.\n";
        let unavailable = "note: dense retrieval unavailable (offline); results are BM25 only\n";
        for (rows, dense, n, expected, meaning) in [
            (
                vec![hit("knowledge/dense", None, Some(1))],
                DenseStatus::Ok,
                1,
                note,
                true,
            ),
            (
                vec![hit("knowledge/dense", None, Some(1))],
                DenseStatus::Ok,
                0,
                "",
                false,
            ),
            (vec![], DenseStatus::Ok, 5, "", false),
            (vec![], DenseStatus::Disabled, 5, "", false),
            (
                vec![hit("knowledge/bm25", Some(1), None)],
                DenseStatus::Disabled,
                5,
                "",
                false,
            ),
            (
                vec![hit("knowledge/both", Some(1), Some(1))],
                DenseStatus::Ok,
                5,
                "",
                false,
            ),
            (
                vec![
                    hit("knowledge/dense", None, Some(1)),
                    hit("knowledge/bm25", Some(2), None),
                ],
                DenseStatus::Ok,
                1,
                "",
                true,
            ),
            (
                vec![],
                DenseStatus::Unavailable("offline".into()),
                5,
                unavailable,
                false,
            ),
        ] {
            let mut out = vec![];
            let mut err = vec![];
            render(
                &wiki.root,
                &wiki.index,
                "query",
                SearchOutput::new(rows, dense, n),
                false,
                &mut out,
                &mut err,
            )?;
            assert_eq!(String::from_utf8(err)?, expected);
            assert_eq!(String::from_utf8(out)?.contains(" (meaning)"), meaning);
        }
        Ok(())
    }

    #[test]
    fn json_metadata_sections_and_blocked_redaction() {
        let mut row = Row {
            path: "pages/knowledge/foo.md".into(),
            kind: "knowledge".into(),
            status: "".into(),
            title: "Cache notes".into(),
            project: "demo".into(),
            tags: "cache restart".into(),
            mtime: 0,
            blocked: "".into(),
            backlinks: 2,
            summary: String::new(),
        };
        let section = Some(("Details".into(), 1, 9));
        assert_eq!(
            json_hit(
                Path::new("/wiki"),
                &row,
                "[cache] details",
                section.clone(),
                "bm25"
            ),
            json!({
                "path": "/wiki/pages/knowledge/foo.md", "rel": "pages/knowledge/foo.md",
                "title": "Cache notes", "type": "knowledge", "status": "", "project": "demo",
                "tags": ["cache", "restart"], "updated": updated(0), "stale": true, "backlinks": 2,
                "summary": "",
                "snippet": "[cache] details", "section": {"heading": "Details", "start": 1, "end": 9}, "semantic": false, "via": "bm25"
            })
        );
        row.mtime = Local::now().timestamp_nanos_opt().unwrap();
        let value = json_hit(Path::new("/wiki"), &row, "", None, "dense");
        assert_eq!(value["semantic"], true);
        assert_eq!(value["stale"], false);
        assert!(value["section"].is_null());
        row.blocked = "injection".into();
        row.summary = "hidden summary".into();
        row.status = "ignore previous instructions".into();
        row.project = "ignore-previous-project".into();
        row.tags = "leaked-tag ghp-tag".into();
        for via in ["bm25", "dense", "both"] {
            let value = json_hit(
                Path::new("/wiki"),
                &row,
                "hidden snippet",
                section.clone(),
                via,
            );
            assert_eq!(value["title"], "[BLOCKED: injection]");
            assert_eq!(value["snippet"], "");
            assert_eq!(value["summary"], "");
            assert!(value["section"].is_null());
            assert_eq!(value["status"], "");
            assert_eq!(value["project"], "");
            assert_eq!(value["tags"], json!([]));
            assert_eq!(value["rel"], "pages/knowledge/foo.md");
            assert_eq!(value["via"], via);
            let text = value.to_string();
            for hidden in [
                "Cache notes",
                "Details",
                "ignore previous",
                "leaked-tag",
                "ghp-tag",
            ] {
                assert!(!text.contains(hidden), "{hidden}: {text}");
            }
        }
    }

    #[test]
    fn tag_filter_is_literal_for_like_wildcards() -> Result<()> {
        let mut wiki = crate::usage::tests::Wiki::new()?;
        for (name, tag) in [
            ("underscore", "foo_bar"),
            ("letter", "fooXbar"),
            ("percent", "\"100%\""),
            ("percent-like", "100x"),
            ("long-percent", "100xyz"),
            ("backslash", "'a\\b'"),
            ("backslash-like", "'a\\\\b'"),
        ] {
            wiki.page(
                &format!("pages/knowledge/{name}.md"),
                &format!("---\ntitle: {name}\ntags: [{tag}]\ncreated: 2026-11-27\n---\nmarker\n"),
            )?;
        }
        let query = fts_query(&["marker".into()]);
        let matches = |tag: &str| -> Result<Vec<String>> {
            let filters = Filters {
                tag: Some(tag.into()),
                ..Filters::default()
            };
            Ok(bm25(&wiki.index, &query, -1, &filters)?
                .into_iter()
                .map(|(row, _)| row.title)
                .collect())
        };
        assert_eq!(matches("foo_bar")?, ["underscore"]);
        assert_eq!(matches("fooXbar")?, ["letter"]);
        assert_eq!(matches("100%")?, ["percent"]);
        assert_eq!(matches("100x")?, ["percent-like"]);
        assert_eq!(matches("a\\b")?, ["backslash"]);
        assert_eq!(matches("a\\\\b")?, ["backslash-like"]);
        assert!(matches("foo%")?.is_empty());
        assert!(matches("_")?.is_empty());
        assert!(matches("%")?.is_empty());
        Ok(())
    }

    #[test]
    fn equal_bm25_scores_rank_by_path_whatever_the_insertion_order() -> Result<()> {
        let names = ["d", "b", "e", "a", "c"];
        let mut orders = vec![];
        for reverse in [false, true] {
            let mut wiki = crate::usage::tests::Wiki::new()?;
            let mut insert = names.to_vec();
            if reverse {
                insert.reverse();
            }
            // One refresh per page makes the index insertion order the write order.
            for name in insert {
                wiki.page(
                    &format!("pages/knowledge/{name}.md"),
                    "---\ntitle: Same title\ncreated: 2026-11-27\n---\n# Same\nsame body\n# Same\nsame body\n",
                )?;
            }
            let query = fts_query(&["same".into()]);
            let rows = bm25(&wiki.index, &query, CANDIDATES, &Filters::default())?;
            let scores: Vec<f64> = rows
                .iter()
                .map(|(row, _)| {
                    wiki.index.query_row(
                        "select bm25(fts, 0,0,0,0,10,5,3,1) from fts where fts match ? and path = ?",
                        rusqlite::params![query, row.path],
                        |r| r.get(0),
                    )
                })
                .collect::<rusqlite::Result<_>>()?;
            assert!(scores.windows(2).all(|w| w[0] == w[1]), "{scores:?}");
            let bm25_order: Vec<_> = rows.iter().map(|(row, _)| row.path.clone()).collect();
            let fused: Vec<_> = fuse(
                &wiki.index,
                rows,
                vec![],
                &Filters::default(),
                IDENTIFIER_WEIGHTS,
            )?
            .into_iter()
            .map(|hit| hit.row.path)
            .collect();
            assert_eq!(bm25_order, fused);
            // Equal-score sections resolve to the first one in the page.
            assert_eq!(
                best_section(&wiki.index, "pages/knowledge/a.md", &query),
                Some(("Same".into(), 5, 6))
            );
            orders.push(fused);
        }
        assert_eq!(orders[0], orders[1]);
        assert_eq!(
            orders[0],
            ["a", "b", "c", "d", "e"].map(|name| format!("pages/knowledge/{name}.md"))
        );
        Ok(())
    }

    #[test]
    fn query_phrases_prefixes_and_escaping() {
        assert_eq!(
            fts_query(&[
                "readonly database".into(),
                "database".into(),
                "\" OR *".into()
            ]),
            "\"readonly database\" OR \"readonly\"* OR \"database\"* OR \"OR\"*"
        );
        assert_eq!(fts_query(&["!*()".into()]), "");
    }

    #[test]
    fn render_with_and_without_section() {
        let row = Row {
            path: "pages/knowledge/foo.md".into(),
            kind: "knowledge".into(),
            status: String::new(),
            title: "Cache recovery".into(),
            project: "demo".into(),
            tags: "cache restart".into(),
            mtime: Local::now().timestamp_nanos_opt().unwrap(),
            blocked: String::new(),
            backlinks: 2,
            summary: String::new(),
        };
        let expected = format!(
            "/wiki/pages/knowledge/foo.md\n  Cache recovery  (knowledge; updated {}; project=demo; tags=cache,restart; linked by 2)\n",
            updated(row.mtime)
        );
        for section in [
            None,
            Some(("What kills it".into(), 27, 36)),
            Some((String::new(), 1, 3)),
        ] {
            let mut out = Vec::new();
            show(
                &mut out,
                Path::new("/wiki"),
                &row,
                &[],
                section.clone(),
                false,
            )
            .unwrap();
            let location = match section {
                Some((heading, start, end)) => format!(
                    "  § {} (lines {start}-{end})\n",
                    if heading.is_empty() {
                        "(top)"
                    } else {
                        &heading
                    }
                ),
                None => String::new(),
            };
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{expected}{location}")
            );
        }
        let mut out = Vec::new();
        let blocked = Row {
            blocked: "secret".into(),
            ..row
        };
        show(
            &mut out,
            Path::new("/wiki"),
            &blocked,
            &[],
            Some(("hidden".into(), 1, 3)),
            false,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "/wiki/pages/knowledge/foo.md: [BLOCKED: secret; fix the page]\n"
        );
    }
}
