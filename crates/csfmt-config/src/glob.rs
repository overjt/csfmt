//! Full EditorConfig-compliant glob pattern matcher.
//!
//! Implements the official EditorConfig glob specification:
//! - `*` matches any string of characters except `/`
//! - `**` matches any string of characters including `/` (`**/` at a segment
//!   boundary matches zero or more directories)
//! - `?` matches any single character except `/`
//! - `[seq]` / `[!seq]` character classes and ranges (never matching `/`)
//! - `{s1,s2,s3}` nested brace alternatives
//! - `{num1..num2}` signed integer ranges
//! - `\` backslash escaping of special characters
//! - Official `/` rule: patterns without `/` match in any subdirectory; patterns
//!   containing `/` match relative to the `.editorconfig` directory (stripping a
//!   leading `/` if present).
//!
//! Patterns are compiled into a small NFA and evaluated with state memoization,
//! guaranteeing polynomial worst-case time even on pathological patterns.

/// A compiled EditorConfig glob pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobPattern {
    states: Vec<State>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Literal(char),
    AnyNonSlash,
    CharClass {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    Star,
    DoubleStar,
    /// Consumes characters until a `/` is seen, then can either jump to `next`
    /// or continue consuming further path segments.
    ConsumeUntilSlash {
        next: usize,
    },
    NumRange {
        lo: i64,
        hi: i64,
        allow_leading_zeros: bool,
    },
    Split(Vec<usize>),
    Jump(usize),
    Match,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnyNonSlash,
    Star,
    DoubleStar,
    CharClass {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
    BraceAlt(Vec<Vec<Token>>),
    NumRange {
        lo: i64,
        hi: i64,
        allow_leading_zeros: bool,
    },
}

/// Matches a relative path (accepting `/` or Windows `\` separators) against an
/// EditorConfig section pattern according to the official EditorConfig specification.
pub fn glob_match(pattern: &str, rel_path: &str) -> bool {
    GlobPattern::compile(pattern).is_match(rel_path)
}

/// Matches a path relative to an `.editorconfig` against one of its section names the way
/// Roslyn's `AnalyzerConfig` (and so `dotnet format`) does. It differs from [`glob_match`]
/// in one point: `**` becomes `.*` and the `/` after it stays a literal one, so `**/`
/// stands for at least one directory (`[**/*.cs]` does not match a file next to the
/// `.editorconfig`, `[src/**/*.cs]` none directly in `src`). The implicit prefix of a
/// section name without `/` still matches files at any depth.
pub fn editorconfig_section_match(pattern: &str, rel_path: &str) -> bool {
    GlobPattern::compile_with(pattern, false).is_match(rel_path)
}

impl GlobPattern {
    /// Compiles an EditorConfig section pattern into an NFA matcher.
    pub fn compile(pattern: &str) -> Self {
        Self::compile_with(pattern, true)
    }

    /// `collapse_double_star_slash`: whether `**/` at a segment start also matches zero
    /// directories (the EditorConfig spec, MSBuild); Roslyn's section names do not.
    fn compile_with(pattern: &str, collapse_double_star_slash: bool) -> Self {
        let has_slash = pattern.contains('/');
        let normalized = if has_slash {
            pattern.strip_prefix('/').unwrap_or(pattern)
        } else {
            pattern
        };

        let chars: Vec<char> = normalized.chars().collect();
        let tokens = parse_tokens(&chars);

        let mut states = Vec::new();
        if !has_slash {
            emit_double_star_slash(&mut states);
        }
        compile_tokens(&tokens, true, collapse_double_star_slash, &mut states);
        states.push(State::Match);

        Self { states }
    }

    /// Returns `true` if `rel_path` (with `/` or Windows `\` separators) matches this pattern.
    pub fn is_match(&self, rel_path: &str) -> bool {
        let normalized: Vec<char> = rel_path
            .chars()
            .map(|c| if c == '\\' { '/' } else { c })
            .collect();
        let text: &[char] = if normalized.first() == Some(&'/') {
            &normalized[1..]
        } else {
            &normalized
        };
        let num_states = self.states.len();
        let stride = text.len() + 1;
        let mut visited = vec![false; num_states * stride];
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(32);

        push_state(0, 0, stride, &mut visited, &mut stack);

        while let Some((state_idx, pos)) = stack.pop() {
            match &self.states[state_idx] {
                State::Match => {
                    if pos == text.len() {
                        return true;
                    }
                }
                State::Literal(expected) => {
                    if text.get(pos) == Some(expected) {
                        push_state(state_idx + 1, pos + 1, stride, &mut visited, &mut stack);
                    }
                }
                State::AnyNonSlash => {
                    if let Some(&ch) = text.get(pos)
                        && ch != '/'
                    {
                        push_state(state_idx + 1, pos + 1, stride, &mut visited, &mut stack);
                    }
                }
                State::CharClass { negated, ranges } => {
                    if let Some(&ch) = text.get(pos)
                        && ch != '/'
                    {
                        let in_set = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                        let matched = if *negated { !in_set } else { in_set };
                        if matched {
                            push_state(state_idx + 1, pos + 1, stride, &mut visited, &mut stack);
                        }
                    }
                }
                State::Star => {
                    push_state(state_idx + 1, pos, stride, &mut visited, &mut stack);
                    if let Some(&ch) = text.get(pos)
                        && ch != '/'
                    {
                        push_state(state_idx, pos + 1, stride, &mut visited, &mut stack);
                    }
                }
                State::DoubleStar => {
                    push_state(state_idx + 1, pos, stride, &mut visited, &mut stack);
                    if pos < text.len() {
                        push_state(state_idx, pos + 1, stride, &mut visited, &mut stack);
                    }
                }
                State::ConsumeUntilSlash { next } => {
                    if let Some(&ch) = text.get(pos) {
                        if ch == '/' {
                            push_state(*next, pos + 1, stride, &mut visited, &mut stack);
                        }
                        push_state(state_idx, pos + 1, stride, &mut visited, &mut stack);
                    }
                }
                State::NumRange {
                    lo,
                    hi,
                    allow_leading_zeros,
                } => {
                    for end in matching_int_prefixes(text, pos, *lo, *hi, *allow_leading_zeros) {
                        push_state(state_idx + 1, end, stride, &mut visited, &mut stack);
                    }
                }
                State::Split(targets) => {
                    for &target in targets {
                        push_state(target, pos, stride, &mut visited, &mut stack);
                    }
                }
                State::Jump(target) => {
                    push_state(*target, pos, stride, &mut visited, &mut stack);
                }
            }
        }

        false
    }
}

#[inline]
fn push_state(
    state_idx: usize,
    pos: usize,
    stride: usize,
    visited: &mut [bool],
    stack: &mut Vec<(usize, usize)>,
) {
    let key = state_idx * stride + pos;
    if !visited[key] {
        visited[key] = true;
        stack.push((state_idx, pos));
    }
}

/// Emits states matching zero or more path segments (`**/`).
fn emit_double_star_slash(states: &mut Vec<State>) {
    let split_idx = states.len();
    let consume_idx = split_idx + 1;
    let next_idx = split_idx + 2;
    states.push(State::Split(vec![next_idx, consume_idx]));
    states.push(State::ConsumeUntilSlash { next: next_idx });
}

/// `collapse`: whether `**/` at a segment start matches zero or more directories.
fn compile_tokens(
    tokens: &[Token],
    mut at_segment_start: bool,
    collapse: bool,
    states: &mut Vec<State>,
) {
    let mut i = 0;
    while i < tokens.len() {
        // Collapse `**/` at a segment boundary into zero-or-more directory segments.
        if collapse
            && at_segment_start
            && tokens[i] == Token::DoubleStar
            && tokens.get(i + 1) == Some(&Token::Literal('/'))
        {
            emit_double_star_slash(states);
            i += 2;
            at_segment_start = true;
            continue;
        }

        match &tokens[i] {
            Token::Literal(ch) => {
                states.push(State::Literal(*ch));
                at_segment_start = *ch == '/';
            }
            Token::AnyNonSlash => {
                states.push(State::AnyNonSlash);
                at_segment_start = false;
            }
            Token::Star => {
                states.push(State::Star);
                at_segment_start = false;
            }
            Token::DoubleStar => {
                states.push(State::DoubleStar);
                at_segment_start = false;
            }
            Token::CharClass { negated, ranges } => {
                states.push(State::CharClass {
                    negated: *negated,
                    ranges: ranges.clone(),
                });
                at_segment_start = false;
            }
            Token::NumRange {
                lo,
                hi,
                allow_leading_zeros,
            } => {
                states.push(State::NumRange {
                    lo: *lo,
                    hi: *hi,
                    allow_leading_zeros: *allow_leading_zeros,
                });
                at_segment_start = false;
            }
            Token::BraceAlt(branches) => {
                let split_idx = states.len();
                states.push(State::Split(Vec::new()));

                let mut branch_starts = Vec::with_capacity(branches.len());
                let mut branch_jumps = Vec::with_capacity(branches.len());

                for branch in branches {
                    branch_starts.push(states.len());
                    compile_tokens(branch, at_segment_start, collapse, states);
                    let jump_idx = states.len();
                    states.push(State::Jump(0));
                    branch_jumps.push(jump_idx);
                }

                let after_idx = states.len();
                states[split_idx] = State::Split(branch_starts);
                for jump_idx in branch_jumps {
                    states[jump_idx] = State::Jump(after_idx);
                }
                at_segment_start = !branches.is_empty()
                    && branches
                        .iter()
                        .all(|b| matches!(b.last(), Some(Token::Literal('/'))));
            }
        }
        i += 1;
    }
}

fn parse_tokens(chars: &[char]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if i + 1 < chars.len() {
                    tokens.push(Token::Literal(chars[i + 1]));
                    i += 2;
                } else {
                    tokens.push(Token::Literal('\\'));
                    i += 1;
                }
            }
            '*' => {
                let start = i;
                while i < chars.len() && chars[i] == '*' {
                    i += 1;
                }
                let tok = if i - start >= 2 {
                    Token::DoubleStar
                } else {
                    Token::Star
                };
                if tokens.last() != Some(&tok) {
                    tokens.push(tok);
                }
            }
            '?' => {
                tokens.push(Token::AnyNonSlash);
                i += 1;
            }
            '[' => {
                if let Some((tok, next_i)) = parse_char_class(chars, i) {
                    tokens.push(tok);
                    i = next_i;
                } else {
                    tokens.push(Token::Literal('['));
                    i += 1;
                }
            }
            '{' => {
                if let Some((tok, next_i)) = parse_brace(chars, i) {
                    tokens.push(tok);
                    i = next_i;
                } else {
                    tokens.push(Token::Literal('{'));
                    i += 1;
                }
            }
            ch => {
                tokens.push(Token::Literal(ch));
                i += 1;
            }
        }
    }

    tokens
}

fn parse_char_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    debug_assert_eq!(chars[start], '[');
    let mut i = start + 1;
    if i >= chars.len() {
        return None;
    }

    let negated = if chars[i] == '!' {
        i += 1;
        true
    } else {
        false
    };

    // Find closing `]` (respecting backslash escapes and a literal leading `]`).
    let body_start = i;
    let mut close = None;
    let mut scan = i;
    while scan < chars.len() {
        if chars[scan] == '\\' && scan + 1 < chars.len() {
            scan += 2;
            continue;
        }
        if chars[scan] == ']' && scan > body_start {
            close = Some(scan);
            break;
        }
        scan += 1;
    }
    let close = close?;

    let mut ranges = Vec::new();
    while i < close {
        let (first, next_after_first) = read_class_char(chars, i, close);
        i = next_after_first;

        // Check for an unescaped `-` range with a following character before `]`.
        if i + 1 < close && chars[i] == '-' {
            let (end, next_after_end) = read_class_char(chars, i + 1, close);
            i = next_after_end;
            if first <= end {
                ranges.push((first, end));
            }
        } else {
            ranges.push((first, first));
        }
    }

    Some((Token::CharClass { negated, ranges }, close + 1))
}

fn read_class_char(chars: &[char], i: usize, close: usize) -> (char, usize) {
    if chars[i] == '\\' && i + 1 < close {
        (chars[i + 1], i + 2)
    } else {
        (chars[i], i + 1)
    }
}

fn parse_brace(chars: &[char], start: usize) -> Option<(Token, usize)> {
    debug_assert_eq!(chars[start], '{');
    let mut depth = 1usize;
    let mut i = start + 1;
    let mut comma_positions = Vec::new();

    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i = (i + 2).min(chars.len());
            }
            '[' => {
                // Skip over character class so `,`, `{`, `}` inside `[...]` are ignored.
                if let Some((_, next_i)) = parse_char_class(chars, i) {
                    i = next_i;
                } else {
                    i += 1;
                }
            }
            '{' => {
                depth += 1;
                i += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let close = i;
                    if !comma_positions.is_empty() {
                        let mut branches = Vec::with_capacity(comma_positions.len() + 1);
                        let mut seg_start = start + 1;
                        for comma_pos in comma_positions {
                            branches.push(parse_tokens(&chars[seg_start..comma_pos]));
                            seg_start = comma_pos + 1;
                        }
                        branches.push(parse_tokens(&chars[seg_start..close]));
                        return Some((Token::BraceAlt(branches), close + 1));
                    }

                    // No top-level comma: check for integer range `{num1..num2}`.
                    let inner = &chars[start + 1..close];
                    if let Some((lo, hi, allow_leading_zeros)) = parse_num_range(inner) {
                        return Some((
                            Token::NumRange {
                                lo,
                                hi,
                                allow_leading_zeros,
                            },
                            close + 1,
                        ));
                    }

                    // Roslyn's section matcher (`TryCompileChoice`) reads any brace group as a
                    // choice, so `{cs}` matches `cs` and `{}` the empty string, unlike the
                    // EditorConfig spec, which keeps a group without `,` or `..` literal.
                    return Some((Token::BraceAlt(vec![parse_tokens(inner)]), close + 1));
                }
                i += 1;
            }
            ',' if depth == 1 => {
                comma_positions.push(i);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    None
}

fn parse_num_range(inner: &[char]) -> Option<(i64, i64, bool)> {
    let text: String = inner.iter().collect();
    let (left, right) = text.split_once("..")?;
    if !is_signed_digits(left) || !is_signed_digits(right) {
        return None;
    }
    let a = left.parse::<i64>().ok()?;
    let b = right.parse::<i64>().ok()?;
    let allow_leading_zeros = has_leading_zero(left) || has_leading_zero(right);
    Some((a.min(b), a.max(b), allow_leading_zeros))
}

fn is_signed_digits(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn has_leading_zero(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    digits.len() > 1 && digits.starts_with('0')
}

fn matching_int_prefixes(
    text: &[char],
    pos: usize,
    lo: i64,
    hi: i64,
    allow_leading_zeros: bool,
) -> Vec<usize> {
    let mut results = Vec::new();
    if pos >= text.len() {
        return results;
    }

    let mut i = pos;
    let negative = if text[i] == '-' {
        i += 1;
        true
    } else {
        false
    };

    let digits_start = i;
    while i < text.len() && text[i].is_ascii_digit() {
        let digits_len = i - digits_start + 1;
        let first_digit = text[digits_start];

        // Reject `-0` and reject leading zeros unless explicitly present in pattern.
        let invalid_zero = if digits_len == 1 {
            negative && first_digit == '0'
        } else {
            first_digit == '0' && !allow_leading_zeros
        };

        if !invalid_zero {
            let slice: String = text[pos..=i].iter().collect();
            if let Ok(val) = slice.parse::<i64>()
                && val >= lo
                && val <= hi
            {
                results.push(i + 1);
            }
        }
        i += 1;
    }

    results
}
