//! Compile a user search string into the expressions pish's search routes consume.
//!
//! Ported from hermes' `_sanitize_fts5_query` / `_or_relaxed_query`: balanced
//! quoted phrases survive, FTS5 syntax characters are neutralised, dotted and
//! hyphenated words stay whole phrases, uppercase `AND` / `OR` / `NOT` keep their
//! meaning and a trailing `*` stays a prefix query. One compile result feeds the
//! FTS5 exact query, the any-term retry, the trigram gate and the LIKE fallback,
//! so every route agrees on what the user asked for.

use std::sync::LazyLock;

use regex::Regex;

/// Longest query honoured; the rest is cut before parsing.
const MAX_QUERY_CHARS: usize = 2_048;

/// A balanced `"quoted phrase"`. An unmatched quote is left to the special-char
/// pass, which turns it into whitespace.
static QUOTED_PHRASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]*""#).expect("static regex is valid"));

/// FTS5 syntax characters; an unquoted one either changes the query's meaning
/// (`col:term`, `near()`, boolean operators) or raises a syntax error.
static FTS_SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[+{}():"^@/#&|~\[\]<>,;!?$=\\']"#).expect("static regex is valid")
});

/// `chat-send`, `P2.2`, `my-app.config.ts`: unicode61 splits these, so they are
/// quoted to match as one phrase (the same rule hermes applies).
static DOTTED_TERM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\w+(?:[._-]\w+)+)\b").expect("static regex is valid"));

/// One search unit: a quoted phrase stays whole, everything else is a word.
static SEARCH_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]+"|\S+"#).expect("static regex is valid"));

/// A compiled query. Every field comes from the same sanitised text, so the
/// exact expression, the any-term retry and the LIKE terms cannot disagree.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SearchQuery {
    /// FTS5 expression with explicit operators preserved; plain terms are
    /// implicitly ANDed, as in hermes.
    pub exact: String,
    /// Non-operator units with quotes and a trailing `*` stripped; these drive
    /// the trigram gate and the LIKE fallback.
    pub units: Vec<String>,
    /// Every unit as its own quoted phrase: the trigram tokenizer has no prefix
    /// syntax, and quoting also keeps bare FTS5 syntax out of the index query.
    pub trigram: String,
    /// `units` ORed, or `None` when the query has fewer than two units or an
    /// explicit `OR` / `NOT` (the caller already stated exact semantics).
    pub any_term: Option<String>,
    /// The query holds CJK text, so it must route through trigram / LIKE.
    pub cjk: bool,
}

impl SearchQuery {
    /// Every unit is long enough to produce trigrams.
    pub fn trigram_eligible(&self) -> bool {
        !self.units.is_empty() && self.units.iter().all(|unit| unit.chars().count() >= 3)
    }

    /// CJK trigram route: enough CJK characters overall and no short CJK
    /// fragment the trigram tokenizer cannot index.
    pub fn trigram_route_ok(&self) -> bool {
        if self.units.is_empty() || cjk_count(&self.exact) < 3 {
            return false;
        }
        self.units
            .iter()
            .all(|unit| unit.chars().count() >= 3 && (!contains_cjk(unit) || cjk_count(unit) >= 3))
    }
}

/// Parse `input` into the expressions every search route uses.
pub(super) fn compile(input: &str) -> SearchQuery {
    let exact = sanitize(input);
    let tokens: Vec<&str> = SEARCH_TOKEN
        .find_iter(&exact)
        .map(|token| token.as_str())
        .collect();
    let units: Vec<String> = tokens
        .iter()
        .filter(|token| !is_operator(token))
        .map(|token| unit_text(token))
        .filter(|unit| !unit.is_empty())
        .collect();
    let any_term = any_term_expression(&tokens);
    let trigram = trigram_expression(&tokens);
    let cjk = exact.chars().any(is_cjk);
    SearchQuery {
        exact,
        units,
        trigram,
        any_term,
        cjk,
    }
}

/// Every unit as a quoted phrase, operators kept: the trigram tokenizer has no
/// prefix syntax, and quoting keeps bare FTS5 syntax out of the index query.
fn trigram_expression(tokens: &[&str]) -> String {
    tokens
        .iter()
        .filter_map(|token| {
            if is_operator(token) {
                return Some((*token).to_string());
            }
            let unit = unit_text(token);
            (!unit.is_empty()).then(|| format!("\"{}\"", unit.replace('"', "\"\"")))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Neutralise FTS5 syntax while keeping the query's meaning. Steps mirror
/// hermes so both agents interpret a pasted query the same way.
fn sanitize(input: &str) -> String {
    let mut text: String = input.chars().take(MAX_QUERY_CHARS).collect();
    if text.trim().is_empty() {
        return String::new();
    }

    // 1. Protect balanced quoted phrases behind placeholders. A stray quote is
    //    dropped in step 2, so it can never reach FTS5's parser.
    let mut phrases: Vec<String> = Vec::new();
    let mut protected = String::with_capacity(text.len());
    let mut last = 0;
    for found in QUOTED_PHRASE.find_iter(&text) {
        protected.push_str(&text[last..found.start()]);
        if found.as_str().len() > 2 {
            // Padding keeps punctuation glued to the quote (`"foo".`) in its own
            // token, so step 5b can drop it without touching the phrase.
            protected.push_str(&format!(" \u{0}{}\u{0} ", phrases.len()));
            phrases.push(found.as_str().to_string());
        } else {
            protected.push(' ');
        }
        last = found.end();
    }
    protected.push_str(&text[last..]);
    text = protected;

    // 2. Quotes and every other FTS5 syntax character become whitespace.
    text = text.replace('"', " ");
    text = FTS_SPECIAL.replace_all(&text, " ").into_owned();

    // 3. `*` is only a prefix operator: collapse runs and drop a leading one.
    let mut collapsed = String::with_capacity(text.len());
    let mut previous_star = false;
    for ch in text.chars() {
        let star = ch == '*';
        if star && previous_star {
            continue;
        }
        let at_boundary = collapsed.is_empty()
            || collapsed
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        if !(star && at_boundary) {
            collapsed.push(ch);
        }
        previous_star = star;
    }
    text = collapsed;

    // 4. A dangling boolean operator is an FTS5 syntax error; one at each end
    //    carries no meaning anyway.
    let mut words: Vec<&str> = text.split_whitespace().collect();
    while words.first().is_some_and(|word| is_operator(word)) {
        words.remove(0);
    }
    while words.last().is_some_and(|word| is_operator(word)) {
        words.pop();
    }
    text = words.join(" ");

    // 5. Dotted / hyphenated words stay one phrase.
    text = DOTTED_TERM.replace_all(&text, "\"$1\"").into_owned();

    // 5b. Punctuation glued to a word (`Rust.`, `-quick`, `100%`) is not part
    //     of the term, but FTS5 rejects it as a bareword and the caller would
    //     then answer from the LIKE OR-scan, silently widening the query.
    text = text
        .split_whitespace()
        .filter_map(normalize_token)
        .collect::<Vec<_>>()
        .join(" ");

    // 6. Restore the protected phrases.
    for (index, phrase) in phrases.iter().enumerate() {
        text = text.replace(&format!("\u{0}{index}\u{0}"), phrase);
    }
    text.trim().to_string()
}

/// One whitespace token after punctuation neutralisation. A protected phrase
/// placeholder or a quoted dotted term is kept; punctuation glued to a
/// bareword is dropped; a term FTS5 still cannot parse bare is quoted.
fn normalize_token(token: &str) -> Option<String> {
    if token.contains('\u{0}') {
        return Some(token.to_string());
    }
    if token.starts_with('"') {
        let close = token.rfind('"')?;
        let suffix = &token[close + 1..];
        if suffix.is_empty() || suffix.chars().all(|ch| ch == '*') {
            return Some(token.to_string());
        }
        return Some(token[..=close].to_string());
    }
    if is_operator(token) {
        return Some(token.to_string());
    }
    let trimmed = token.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '*');
    if trimmed.is_empty() {
        return None;
    }
    let body = trimmed.trim_end_matches('*');
    let star = if body.len() < trimmed.len() { "*" } else { "" };
    if body.is_empty() {
        return None;
    }
    if body.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
        return Some(trimmed.to_string());
    }
    Some(format!("\"{}\"{star}", body.replace('"', "\"\"")))
}

/// `units` ORed when relaxation applies (hermes `_or_relaxed_query`).
fn any_term_expression(tokens: &[&str]) -> Option<String> {
    let mut units = Vec::with_capacity(tokens.len());
    for token in tokens {
        if token.eq_ignore_ascii_case("OR") || token.eq_ignore_ascii_case("NOT") {
            return None;
        }
        if token.eq_ignore_ascii_case("AND") {
            continue;
        }
        units.push(*token);
    }
    (units.len() >= 2).then(|| units.join(" OR "))
}

/// A LIKE unit: surrounding quotes and the prefix wildcard carry no meaning to
/// a substring match.
fn unit_text(token: &str) -> String {
    token
        .trim_end_matches('*')
        .trim_matches('"')
        .trim()
        .to_string()
}

fn is_operator(token: &str) -> bool {
    token.eq_ignore_ascii_case("AND")
        || token.eq_ignore_ascii_case("OR")
        || token.eq_ignore_ascii_case("NOT")
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0x20000..=0x2A6DF
    )
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(is_cjk)
}

fn cjk_count(text: &str) -> usize {
    text.chars().filter(|ch| is_cjk(*ch)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(input: &str) -> String {
        compile(input).exact
    }

    #[test]
    fn plain_words_keep_implicit_and_and_prefix_queries() {
        assert_eq!(exact("alpha beta"), "alpha beta");
        assert_eq!(exact("log*"), "log*");
        assert_eq!(exact("alpha AND beta"), "alpha AND beta");
    }

    #[test]
    fn quoted_phrases_survive_and_stray_quotes_are_dropped() {
        assert_eq!(
            exact("\"docker networking\" tls"),
            "\"docker networking\" tls"
        );
        assert_eq!(exact("\"unterminated tls"), "unterminated tls");
    }

    #[test]
    fn fts_syntax_characters_are_neutralised() {
        assert_eq!(exact("TODO: fix (now!)"), "TODO fix now");
        assert_eq!(exact("a+b"), "a b");
        assert_eq!(exact("col:term"), "col term");
    }

    #[test]
    fn glued_punctuation_is_trimmed_instead_of_erroring() {
        // FTS5 rejects these barewords; trimming keeps the term searchable.
        assert_eq!(exact("Rust."), "Rust");
        assert_eq!(exact("-quick"), "quick");
        assert_eq!(exact("100%"), "100");
        assert_eq!(exact(".gitignore"), "gitignore");
        // A dotted term stays a quoted phrase; only the trailing dot is dropped.
        assert_eq!(exact("v1.2."), "\"v1.2\"");
        assert_eq!(exact("\"docker networking\"."), "\"docker networking\"");
        assert_eq!(compile("v1.2.").units, vec!["v1.2"]);
    }

    #[test]
    fn dotted_and_hyphenated_terms_stay_one_phrase() {
        assert_eq!(exact("my-app.config.ts"), "\"my-app.config.ts\"");
        assert_eq!(exact("P2.2"), "\"P2.2\"");
        assert_eq!(exact("chat-send"), "\"chat-send\"");
    }

    #[test]
    fn dangling_operators_are_dropped() {
        assert_eq!(exact("AND alpha"), "alpha");
        assert_eq!(exact("alpha OR"), "alpha");
        assert_eq!(exact("OR"), "");
    }

    #[test]
    fn any_term_needs_two_units_and_no_explicit_or_not() {
        assert_eq!(
            compile("\"docker networking\" tls").any_term.as_deref(),
            Some("\"docker networking\" OR tls")
        );
        assert_eq!(
            compile("alpha AND beta").any_term.as_deref(),
            Some("alpha OR beta")
        );
        assert!(compile("alpha").any_term.is_none());
        assert!(compile("alpha OR beta").any_term.is_none());
        assert!(compile("alpha NOT beta").any_term.is_none());
    }

    #[test]
    fn units_drive_the_like_and_trigram_routes() {
        let compiled = compile("\"docker networking\" tls*");
        assert_eq!(compiled.units, vec!["docker networking", "tls"]);
        assert_eq!(compiled.trigram, "\"docker networking\" \"tls\"");
        assert!(compiled.trigram_eligible());
        assert!(!compiled.cjk);
        assert_eq!(
            compile("standup NOT Thursday").trigram,
            "\"standup\" NOT \"Thursday\""
        );
    }

    #[test]
    fn cjk_units_gate_the_trigram_route() {
        let long = compile("出去散步");
        assert!(long.cjk && long.trigram_route_ok());
        assert!(long.trigram_eligible());

        let short = compile("天气");
        assert!(short.cjk && !short.trigram_route_ok());
        assert!(!short.trigram_eligible());
    }
}
