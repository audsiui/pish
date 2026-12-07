//! LaTeX macros in prose become the Unicode symbols they name.
//!
//! Models write `A \rightarrow B` or `$x \leq y$` in ordinary chat replies.
//! MarkdownV2 has no math, so Telegram showed the raw backslash macro; the rich
//! message endpoint typesets math itself, so there only the macros outside a
//! math span are mapped. Ported from hermes-agent's
//! `plugins/platforms/telegram/telegram_latex.py`: unknown macros, code, paths
//! (`C:\in`, `a/\to`, `.\to\x`, `%APPDATA%\top`) and URLs stay as written.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

/// Known macro names and the symbol each one names. Ported verbatim from
/// hermes-agent's `_MACROS`.
fn macro_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        // arrows
        "to" | "rightarrow" => "→",
        "leftarrow" | "gets" => "←",
        "leftrightarrow" => "↔",
        "Rightarrow" => "⇒",
        "Leftarrow" => "⇐",
        "Leftrightarrow" => "⇔",
        "longrightarrow" => "⟶",
        "longleftarrow" => "⟵",
        "Longrightarrow" | "implies" => "⟹",
        "Longleftarrow" => "⟸",
        "iff" => "⟺",
        "mapsto" => "↦",
        "uparrow" => "↑",
        "downarrow" => "↓",
        "nearrow" => "↗",
        "searrow" => "↘",
        // relations
        "leq" | "le" => "≤",
        "geq" | "ge" => "≥",
        "neq" | "ne" => "≠",
        "approx" => "≈",
        "equiv" => "≡",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "propto" => "∝",
        "ll" => "≪",
        "gg" => "≫",
        "perp" => "⊥",
        "parallel" => "∥",
        // operators
        "times" => "×",
        "div" => "÷",
        "pm" => "±",
        "mp" => "∓",
        "cdot" => "·",
        "circ" => "∘",
        "bullet" => "•",
        "star" => "⋆",
        "oplus" => "⊕",
        "otimes" => "⊗",
        // sets and logic
        "in" => "∈",
        "notin" => "∉",
        "ni" => "∋",
        "subset" => "⊂",
        "supset" => "⊃",
        "subseteq" => "⊆",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "forall" => "∀",
        "exists" => "∃",
        "nexists" => "∄",
        "emptyset" | "varnothing" => "∅",
        "setminus" => "∖",
        "land" | "wedge" => "∧",
        "lor" | "vee" => "∨",
        "neg" | "lnot" => "¬",
        "top" => "⊤",
        "bot" => "⊥",
        // calculus
        "infty" => "∞",
        "partial" => "∂",
        "nabla" => "∇",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "oint" => "∮",
        "sqrt" => "√",
        // greek
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "vartheta" => "ϑ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" => "π",
        "rho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        // misc
        "ldots" | "dots" => "…",
        "cdots" => "⋯",
        "langle" => "⟨",
        "rangle" => "⟩",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "angle" => "∠",
        "hbar" => "ℏ",
        "ell" => "ℓ",
        "aleph" => "ℵ",
        "dagger" => "†",
        "checkmark" => "✓",
        "degree" => "°",
        _ => return None,
    })
}

/// Link targets and bare URLs are addresses, never prose: `?q=\to` must reach
/// the server verbatim.
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\]\([^()\n]*(?:\([^()\n]*\)[^()\n]*)*\)|\]\([^)\n]*\)|(?:https?|ftp)://[^\s<>]+|www\.[^\s<>]+",
    )
    .unwrap()
});

/// Literal code and fenced blocks: their backslashes are not prose either.
static CODE_REGION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```.*?(?:```|$)|`[^`\n]*`").unwrap());

pub(crate) fn normalize_latex_mdv2(text: &str) -> Cow<'_, str> {
    normalize(text, false)
}

pub(crate) fn normalize_latex_rich(text: &str) -> Cow<'_, str> {
    normalize(text, true)
}

fn normalize(text: &str, rich: bool) -> Cow<'_, str> {
    if !text.contains('\\') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    for found in URL.find_iter(text) {
        out.push_str(&prose(&text[pos..found.start()], rich));
        out.push_str(found.as_str());
        pos = found.end();
    }
    out.push_str(&prose(&text[pos..], rich));
    Cow::Owned(out)
}

/// Map macros in one prose segment, leaving its math spans alone.
fn prose(text: &str, rich: bool) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if !rich {
        // MarkdownV2 has no math: a `$...$` span that only held macros loses its
        // now-pointless dollars, then every remaining macro is mapped.
        return map_macros(&inline_math_dollars(&chars));
    }
    let spans = kept_math_spans(&chars);
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    for (start, end) in spans {
        if start < pos {
            continue;
        }
        out.push_str(&map_macros(&chars[pos..start]));
        out.extend(&chars[start..end]);
        pos = end;
    }
    out.push_str(&map_macros(&chars[pos..]));
    out
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Map known macros outside code; a path segment or an unknown macro stays.
fn map_macros(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '\\' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match macro_run(chars, i) {
            Some((symbols, end)) => {
                out.push_str(&symbols);
                i = end;
            }
            None => {
                out.push('\\');
                i += 1;
            }
        }
    }
    out
}

/// A run of adjacent known macros starting at `start`, as symbols and where it ends.
///
/// The run is possessive: a path the guard refuses (`\alpha\beta\data`) is left
/// whole rather than shortened to its leading macros.
fn macro_run(chars: &[char], start: usize) -> Option<(String, usize)> {
    if let Some(&before) = start.checked_sub(1).map(|pos| &chars[pos])
        && (is_word(before) || matches!(before, ':' | '/' | '\\' | '.' | '~' | '%'))
    {
        return None;
    }
    let mut symbols = String::new();
    let mut pos = start;
    while chars.get(pos) == Some(&'\\') {
        let name_start = pos + 1;
        let mut name_end = name_start;
        while chars
            .get(name_end)
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            name_end += 1;
        }
        if name_end == name_start {
            break;
        }
        let name: String = chars[name_start..name_end].iter().collect();
        let Some(symbol) = macro_symbol(&name) else {
            break;
        };
        symbols.push_str(symbol);
        pos = name_end;
    }
    if symbols.is_empty() {
        return None;
    }
    if let Some(&next) = chars.get(pos) {
        if next.is_ascii_alphabetic() || next == '-' {
            return None;
        }
        // A following `\word` that is no macro makes this a path, not prose.
        if next == '\\' && chars.get(pos + 1).is_some_and(|ch| is_word(*ch)) {
            return None;
        }
    }
    Some((symbols, pos))
}

/// Replace inline `$...$` spans that only held macros with their symbols.
fn inline_math_dollars(chars: &[char]) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '$'
            && let Some((body_end, end)) = inline_math_span(chars, i)
        {
            let body = &chars[i + 1..body_end];
            if let Some(converted) = convert_math(body, chars, end) {
                out.extend(converted.chars());
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The body end and the position after the closing `$` of a `$...$` span.
fn inline_math_span(chars: &[char], start: usize) -> Option<(usize, usize)> {
    if let Some(&before) = start.checked_sub(1).map(|pos| &chars[pos])
        && (before == '\\' || before == '$' || is_word(before))
    {
        return None;
    }
    let mut end = start + 1;
    while end < chars.len() {
        match chars[end] {
            '$' => break,
            '\n' => return None,
            _ => {}
        }
        if end - start > 120 {
            return None;
        }
        end += 1;
    }
    if end >= chars.len() || end == start + 1 {
        return None;
    }
    if let Some(&after) = chars.get(end + 1)
        && (after == '$' || is_word(after))
    {
        return None;
    }
    Some((end, end + 1))
}

/// `$body$` as text without dollars, or `$body$` with its macros mapped; `None`
/// leaves the span alone (a currency pair, or math no macro explains).
fn convert_math(body: &[char], chars: &[char], span_end: usize) -> Option<String> {
    if body.first().is_some_and(|ch| ch.is_ascii_digit()) {
        // Two amounts on one line (`$5 \to $ 10`) are currency, not math.
        let mut cursor = span_end;
        if chars.get(cursor) == Some(&' ') || chars.get(cursor) == Some(&'\t') {
            cursor += 1;
        }
        if chars.get(cursor).is_some_and(|ch| ch.is_ascii_digit()) {
            return None;
        }
    }
    let converted = math_macros(body);
    if converted == body {
        return None;
    }
    let text: String = converted.iter().collect();
    if text.contains('\\') || text.contains('{') {
        Some(format!("${text}$"))
    } else {
        Some(text.trim().to_string())
    }
}

/// Map macros inside a confirmed math span: no path guard there (`$x\leq y$`).
fn math_macros(chars: &[char]) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '\\' || i.checked_sub(1).is_some_and(|pos| chars[pos] == '\\') {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut name_end = name_start;
        while chars
            .get(name_end)
            .is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            name_end += 1;
        }
        let name: String = chars[name_start..name_end].iter().collect();
        match macro_symbol(&name) {
            Some(symbol) => {
                out.extend(symbol.chars());
                i = name_end;
            }
            None => {
                out.push('\\');
                i += 1;
            }
        }
    }
    out
}

/// The math spans a rich message typesets itself: `$$...$$`, `\[...\]`,
/// `\(...\)` and a `$...$` that reads as math rather than a currency amount.
fn kept_math_spans(chars: &[char]) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' {
            let closer = match chars.get(i + 1) {
                Some('[') => Some(']'),
                Some('(') => Some(')'),
                _ => None,
            };
            if let Some(closer) = closer
                && let Some(end) = (i + 2..chars.len().saturating_sub(1))
                    .find(|&pos| chars[pos] == '\\' && chars.get(pos + 1) == Some(&closer))
            {
                spans.push((i, end + 2));
                i = end + 2;
                continue;
            }
            i += 1;
            continue;
        }
        if chars[i] != '$' {
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'$') {
            if let Some(end) = (i + 2..chars.len().saturating_sub(1))
                .find(|&pos| chars[pos] == '$' && chars.get(pos + 1) == Some(&'$'))
            {
                spans.push((i, end + 2));
                i = end + 2;
                continue;
            }
            i += 2;
            continue;
        }
        if let Some((body_end, end)) = inline_math_span(chars, i) {
            let body = &chars[i + 1..body_end];
            if body.iter().any(|&ch| ch == '\\' || ch == '{' || ch == '}') {
                spans.push((i, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    spans
}

/// Escape currency `$` for `sendRichMessage`; real math, code and `\$` stay.
pub(crate) fn escape_rich_currency_dollars(text: &str) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    for found in CODE_REGION.find_iter(text) {
        out.push_str(&escape_dollars(&text[pos..found.start()]));
        out.push_str(found.as_str());
        pos = found.end();
    }
    out.push_str(&escape_dollars(&text[pos..]));
    out
}

fn escape_dollars(prose: &str) -> String {
    if !prose.contains('$') {
        return prose.to_string();
    }
    let chars: Vec<char> = prose.chars().collect();
    let mut out = String::with_capacity(prose.len() + 8);
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1) == Some(&'$') {
            out.push_str("\\$");
            i += 2;
            continue;
        }
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'$') {
            // `$$...$$` is display math: the client typesets it.
            match (i + 2..chars.len().saturating_sub(1))
                .find(|&pos| chars[pos] == '$' && chars.get(pos + 1) == Some(&'$'))
            {
                Some(end) => {
                    out.extend(&chars[i..end + 2]);
                    i = end + 2;
                }
                None => {
                    out.push('$');
                    i += 1;
                }
            }
            continue;
        }
        let before = i.checked_sub(1).map(|pos| chars[pos]);
        let after = chars.get(i + 1).copied();
        let amount = after.is_some_and(|ch| ch.is_ascii_digit())
            && !matches!(before, Some('\\') | Some('$'));
        // `US$ 10`: a capitalized amount, not a formula delimited by dollars.
        let suffix_amount = before.is_some_and(|ch| ch.is_ascii_uppercase()) && {
            let mut cursor = i + 1;
            while chars.get(cursor) == Some(&' ') {
                cursor += 1;
            }
            chars.get(cursor).is_some_and(|ch| ch.is_ascii_digit())
        };
        if amount || suffix_amount {
            out.push_str("\\$");
        } else {
            out.push('$');
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_relations_and_greek_become_symbols() {
        assert_eq!(normalize_latex_mdv2(r"A \rightarrow B"), "A → B");
        assert_eq!(normalize_latex_mdv2(r"\alpha \leq \beta"), "α ≤ β");
        // A run of adjacent macros is one unit.
        assert_eq!(normalize_latex_mdv2(r"\alpha\beta"), "αβ");
    }

    #[test]
    fn inline_math_loses_its_dollars() {
        assert_eq!(normalize_latex_mdv2(r"$x \leq y$"), "x ≤ y");
        // Two amounts on one line are currency, not a formula.
        assert_eq!(normalize_latex_mdv2(r"$5 \to $ 10"), r"$5 → $ 10");
    }

    #[test]
    fn paths_and_urls_keep_their_backslashes() {
        assert_eq!(normalize_latex_mdv2(r"C:\in"), r"C:\in");
        assert_eq!(normalize_latex_mdv2(r"a/\to b"), r"a/\to b");
        assert_eq!(normalize_latex_mdv2(r"%APPDATA%\top"), r"%APPDATA%\top");
        assert_eq!(
            normalize_latex_mdv2(r"https://x/\to?q=\alpha"),
            r"https://x/\to?q=\alpha"
        );
        // A path the guard refuses stays whole, never shortened to its macros.
        assert_eq!(
            normalize_latex_mdv2(r"\alpha\beta\data"),
            r"\alpha\beta\data"
        );
    }

    #[test]
    fn rich_keeps_math_spans_verbatim() {
        assert_eq!(
            normalize_latex_rich(r"costs $x \leq y$ now"),
            r"costs $x \leq y$ now"
        );
        assert_eq!(normalize_latex_rich(r"$E=mc^2$"), r"$E=mc^2$");
        assert_eq!(normalize_latex_rich(r"$$\alpha$$"), r"$$\alpha$$");
        assert_eq!(normalize_latex_rich(r"\[ \leq \]"), r"\[ \leq \]");
        // Outside the span the macro still becomes a symbol.
        assert_eq!(normalize_latex_rich(r"$x$ so \leq"), r"$x$ so ≤");
    }

    #[test]
    fn currency_dollars_are_escaped_but_math_is_not() {
        assert_eq!(
            escape_rich_currency_dollars(r"$5 US$ 10 $x$ $$y$$ \$7"),
            r"\$5 US\$ 10 $x$ $$y$$ \$7"
        );
        assert_eq!(
            escape_rich_currency_dollars("no money here"),
            "no money here"
        );
        assert_eq!(escape_rich_currency_dollars("`$5`"), "`$5`");
    }
}
