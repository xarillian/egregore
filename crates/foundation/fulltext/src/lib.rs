#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Translates web-search syntax into SQLite FTS5 query expressions.
//!
//! Web-search syntax is the query language of PostgreSQL's `websearch_to_tsquery`: plain words, quoted
//! phrases, `or`, and a leading `-`. FTS5 parses its own query syntax, which rejects ordinary input such
//! as `issue-352` or `egregore.db`. FTS5 accepts every expression that [`websearch`] returns.

use std::iter::Peekable;
use std::str::Chars;

#[cfg(test)]
mod tests;

/// Matches no row. FTS5 reads `""` as a phrase with no tokens.
const MATCH_NOTHING: &str = "\"\"";

/// Returns the FTS5 query expression for `input`, written in web-search syntax.
///
/// - Every word must match.
/// - `"quoted words"` match as a phrase.
/// - `or` between two terms matches either side.
/// - A `-` before a word or phrase excludes rows that hold it.
/// - A `*` after a word also matches longer tokens that start with the word.
///
/// Each term reaches FTS5 inside quotes, so FTS5 tokenizes punctuation instead of parsing it, and
/// `issue-352` matches the phrase `issue 352`. FTS5 has no standalone negation. A side of an `or` that
/// only excludes terms is dropped, and input with no included term matches nothing.
pub fn websearch(input: &str) -> String {
    // Split words at a NUL, where SQLite would end the query.
    let tokens = tokens(&input.replace('\0', " "));
    let clauses: Vec<String> = tokens.split(|token| matches!(token, Token::Or)).filter_map(clause).collect();
    if clauses.is_empty() {
        return MATCH_NOTHING.to_owned();
    }
    clauses.join(" OR ")
}

/// One piece of a query: a term, or the `or` between two alternatives.
enum Token {
    Term(Term),
    Or,
}

impl Token {
    fn term(&self) -> Option<&Term> {
        match self {
            Self::Term(term) => Some(term),
            Self::Or => None,
        }
    }
}

/// A word or a quoted phrase.
struct Term {
    text: String,
    sense: Sense,
    reach: Reach,
}

impl Term {
    /// Returns the term as an FTS5 string. The quotes make FTS5 tokenize the text instead of parsing it.
    fn to_fts5(&self) -> String {
        let string = format!("\"{}\"", self.text);
        match self.reach {
            Reach::Whole => string,
            Reach::Prefix => string + "*",
        }
    }
}

/// Whether a matching row must hold a term or must not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sense {
    Include,
    Exclude,
}

/// Whether a term matches only whole tokens, or also longer tokens that start with it.
#[derive(Clone, Copy)]
enum Reach {
    Whole,
    Prefix,
}

/// Renders one alternative as `("a" AND "b" NOT ("c" OR "d"))`, or nothing when it includes no term.
///
/// A `NOT` for each excluded term would nest one level deeper each time, and FTS5 refuses an expression deeper than 256.
fn clause(tokens: &[Token]) -> Option<String> {
    let terms: Vec<&Term> = tokens.iter().filter_map(Token::term).collect();
    let included: Vec<String> =
        terms.iter().filter(|term| term.sense == Sense::Include).map(|term| term.to_fts5()).collect();
    if included.is_empty() {
        return None;
    }
    let excluded: Vec<String> =
        terms.iter().filter(|term| term.sense == Sense::Exclude).map(|term| term.to_fts5()).collect();
    let included = included.join(" AND ");
    if excluded.is_empty() {
        return Some(format!("({included})"));
    }
    Some(format!("({included} NOT ({}))", excluded.join(" OR ")))
}

/// Splits `input` into terms and `or` operators.
fn tokens(input: &str) -> Vec<Token> {
    let mut chars = input.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(first) = chars.next() {
        let token = match first {
            '"' => phrase(&mut chars, Sense::Include),
            '-' => match chars.next_if(|ch| !ch.is_whitespace()) {
                Some('"') => phrase(&mut chars, Sense::Exclude),
                Some(next) => word(next, &mut chars, Sense::Exclude),
                None => None,
            },
            blank if blank.is_whitespace() => None,
            other => word(other, &mut chars, Sense::Include),
        };
        tokens.extend(token);
    }
    tokens
}

/// Reads a bare word that starts with `first`. A bare `or` is the operator, and a trailing `*` makes a
/// prefix term.
fn word(first: char, chars: &mut Peekable<Chars<'_>>, sense: Sense) -> Option<Token> {
    let mut text = String::from(first);
    while let Some(ch) = chars.next_if(|ch| !ch.is_whitespace() && *ch != '"') {
        text.push(ch);
    }
    if sense == Sense::Include && text.eq_ignore_ascii_case("or") {
        return Some(Token::Or);
    }
    match text.strip_suffix('*') {
        Some(start) => term(start, sense, Reach::Prefix),
        None => term(&text, sense, Reach::Whole),
    }
}

/// Reads a phrase up to its closing quote, or to the end of the input when the quote never closes.
fn phrase(chars: &mut Peekable<Chars<'_>>, sense: Sense) -> Option<Token> {
    let text: String = chars.by_ref().take_while(|ch| *ch != '"').collect();
    term(&text, sense, Reach::Whole)
}

/// Builds a term, or nothing when the text holds no letter or digit for FTS5 to match.
fn term(text: &str, sense: Sense, reach: Reach) -> Option<Token> {
    text.chars().any(char::is_alphanumeric).then(|| Token::Term(Term { text: text.to_owned(), sense, reach }))
}
