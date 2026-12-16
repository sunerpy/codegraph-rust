//! A Python class's base list as its head writes it (upstream
//! `pythonBaseList`, `27c904b0`, `bea5e205`): from the `class` line to the
//! `)` that closes the list, which black and ruff put lines below when they
//! wrap a long list one base per line, past a PEP 695 type parameter list
//! between the name and the list (`class Repo[T: (int, str)](Base[T]):`).
//! Comments are left out and strings blanked, so a parenthesis or bracket in
//! either neither opens nor closes anything.
//!
//! The class-head reading of a walk from a class name
//! ([`crate::class_heads`], and the sync's `class_heads` rows through it),
//! the bases a call through an instance reads ([`crate::member_value`],
//! [`crate::python_globals`]) all read a class's bases here, once per class
//! and pass.
//!
//! Cost: one pass over the class's text from its name to the list's `)`,
//! at most [`HEAD_BUDGET`] bytes of it and never past the class's last line;
//! a head that runs past the budget reads as no list (as a class without
//! one). Each class of a file is read once per file's facts, so a file's
//! heads cost at most the budget per class, and for heads that close their
//! list, the bytes of the heads themselves.

use std::sync::Arc;

use codegraph_core::types::Node;

use crate::source_facts::SourceFacts;

/// How many bytes of a class's source, from its name on, its base list is
/// read over at most. A head longer than this (a list of hundreds of bases,
/// or a `(` never closed) reads as none.
pub(crate) const HEAD_BUDGET: usize = 16 * 1024;

/// A class's base list as read from its file.
#[derive(Debug, Default)]
pub(crate) struct BaseList {
    /// What the head writes between the list's parentheses, comments left
    /// out, each string a bare `""`, its lines joined by a space; `None`
    /// for a class without a list.
    pub(crate) text: Option<String>,
}

/// The base list of `class`, read from its own file's `facts` once.
pub(crate) fn base_list(facts: &SourceFacts, class: &Node) -> Arc<BaseList> {
    let Some(first) = usize::try_from(class.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return Arc::default();
    };
    let count = facts.line_count();
    if first >= count {
        return Arc::default();
    }
    let last = usize::try_from(class.end_line.max(class.start_line))
        .unwrap_or(0)
        .saturating_sub(1)
        .min(count - 1);
    facts.python_base_list(&format!("{first}:{last}"), |facts| BaseList {
        text: scan(|index| facts.line(index), first, last, HEAD_BUDGET).text,
    })
}

/// What [`scan`] read: the list, and how many bytes it looked at.
#[derive(Debug)]
struct Scan {
    text: Option<String>,
    /// Read by the tests' bound on the bytes a head costs.
    #[cfg_attr(not(test), allow(dead_code))]
    visited: usize,
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Whether `prefix` is a Python string prefix (`r`, `b`, `f`, `rb`, …).
fn is_string_prefix(prefix: &str) -> bool {
    matches!(
        prefix.to_ascii_lowercase().as_str(),
        "r" | "u" | "b" | "f" | "t" | "br" | "rb" | "fr" | "rf" | "tr" | "rt"
    )
}

/// Read the base list of the class whose `class` line is `first`, over the
/// lines `first..=last` that `line` gives, looking at no more than `budget`
/// bytes: upstream `pythonBaseList`, with strings blanked and a backslash
/// continuation read as white space.
fn scan<'t>(line: impl Fn(usize) -> &'t str, first: usize, last: usize, budget: usize) -> Scan {
    let mut visited = 0usize;
    let none = |visited: usize| Scan {
        text: None,
        visited,
    };
    // `^\s*class\s+\w+` on the class line.
    let head = line(first);
    let Some(after) = head.trim_start().strip_prefix("class") else {
        return none(head.len());
    };
    let name = after.trim_start();
    if name.len() == after.len() {
        return none(head.len());
    }
    let name_len = name
        .char_indices()
        .find(|&(_, ch)| !is_word(ch))
        .map_or(name.len(), |(at, _)| at);
    if name_len == 0 {
        return none(head.len());
    }
    let mut text = String::new();
    // The type parameter brackets open before the list, and the list's
    // parentheses open in it.
    let mut params = 0usize;
    let mut depth = 0usize;
    // The quote of the string being read, and whether it is triple.
    let mut quote: Option<(char, bool)> = None;
    for index in first..=last {
        let full = line(index);
        let rest = if index == first {
            visited += full.len() - name.len() + name_len;
            &name[name_len..]
        } else {
            full
        };
        let mut continued = false;
        let mut at = 0usize;
        while at < rest.len() {
            let Some(ch) = rest[at..].chars().next() else {
                break;
            };
            at += ch.len_utf8();
            visited += ch.len_utf8();
            if visited > budget {
                return none(visited);
            }
            if let Some((open, triple)) = quote {
                if ch == '\\' {
                    match rest[at..].chars().next() {
                        Some(next) => {
                            at += next.len_utf8();
                            visited += next.len_utf8();
                        }
                        None => continued = true,
                    }
                } else if ch == open {
                    if !triple {
                        quote = None;
                    } else if rest[at..].starts_with([open, open]) {
                        at += 2;
                        visited += 2;
                        quote = None;
                    }
                }
                continue;
            }
            match ch {
                '#' => break,
                '"' | '\'' => {
                    let triple = rest[at..].starts_with([ch, ch]);
                    if triple {
                        at += 2;
                        visited += 2;
                    }
                    quote = Some((ch, triple));
                    if depth > 0 {
                        let word = text
                            .char_indices()
                            .rev()
                            .take_while(|&(_, c)| is_word(c))
                            .last()
                            .map_or(text.len(), |(start, _)| start);
                        if is_string_prefix(&text[word..]) {
                            text.truncate(word);
                        }
                        text.push_str("\"\"");
                    }
                    continue;
                }
                _ => {}
            }
            if depth == 0 {
                match ch {
                    '[' => params += 1,
                    ']' => params = params.saturating_sub(1),
                    '(' if params == 0 => depth = 1,
                    '\\' => {}
                    // Anything else after the name and its parameters, such
                    // as `:`, means no base list.
                    _ if params == 0 && !ch.is_whitespace() => return none(visited),
                    _ => {}
                }
                continue;
            }
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    return Scan {
                        text: Some(text),
                        visited,
                    };
                }
            }
            text.push(ch);
        }
        // A string in single quotes ends with its line unless a backslash
        // carries it on.
        if matches!(quote, Some((_, false))) && !continued {
            quote = None;
        }
        if depth > 0 {
            text.push(' ');
        }
        visited += 1;
    }
    none(visited)
}

#[cfg(test)]
mod tests {
    use super::{HEAD_BUDGET, scan};

    /// The list `scan` reads from `text`'s first line, its white space
    /// collapsed.
    fn read(text: &str) -> Option<String> {
        let lines: Vec<&str> = text.lines().collect();
        scan(|index| lines[index], 0, lines.len() - 1, HEAD_BUDGET)
            .text
            .map(|list| list.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// The list from the class line to its closing parenthesis, over lines,
    /// past a PEP 695 parameter list, with comments out and strings blank,
    /// a string prefix with its string.
    #[test]
    fn a_base_list_is_read_to_its_closing_parenthesis() {
        assert_eq!(read("class A(B, C):\n    pass\n").as_deref(), Some("B, C"));
        assert_eq!(
            read("class A(\n    B,  # (no\n    C[\"x)\"],\n):\n").as_deref(),
            Some("B, C[\"\"],")
        );
        assert_eq!(
            read("class A[T: (int, str), *Ts](B[T]):\n").as_deref(),
            Some("B[T]")
        );
        assert_eq!(
            read("class A[\n    K,\n](\n    B,\n):\n").as_deref(),
            Some("B,")
        );
        assert_eq!(
            read("class A(B['''a )\n b ('''], f(x)):\n").as_deref(),
            Some("B[\"\" ], f(x)")
        );
        assert_eq!(read("class A \\\n    (B):\n").as_deref(), Some("B"));
        assert_eq!(read("class A(rb\"(\", B):\n").as_deref(), Some("\"\", B"));
        assert_eq!(read("class A(B, 'x\\\n)'):\n").as_deref(), Some("B, \"\""));
        assert_eq!(read("class A:\n    x = (1)\n"), None);
        assert_eq!(read("class A[T]:\n    x = (1)\n"), None);
        assert_eq!(read("    def f(self):\n"), None);
        assert_eq!(read("class A(B\n    pass\n"), None);
    }

    /// A head is read over at most the budget: a list never closed, or one
    /// past the budget, reads as none, after looking at about the budget's
    /// bytes, whatever the class's length; a head within it is read over
    /// its own bytes.
    #[test]
    fn a_head_is_read_over_the_budget_at_most() {
        let read = |text: &str| {
            let lines: Vec<&str> = text.lines().collect();
            scan(|index| lines[index], 0, lines.len() - 1, HEAD_BUDGET)
        };
        let mut open = String::from("class A(B,\n");
        for index in 0..100_000 {
            open.push_str(&format!("    x{index} = ({index}\n"));
        }
        let scanned = read(&open);
        assert_eq!(scanned.text, None);
        assert!(scanned.visited <= HEAD_BUDGET + 16, "{}", scanned.visited);

        let mut wide = String::from("class A(\n");
        for index in 0..10_000 {
            wide.push_str(&format!("    Base{index},\n"));
        }
        wide.push_str("):\n    pass\n");
        let scanned = read(&wide);
        assert_eq!(scanned.text, None);
        assert!(scanned.visited <= HEAD_BUDGET + 16, "{}", scanned.visited);

        let head = "class A(\n    Base,\n    Mixin,\n):\n";
        let mut file = String::from(head);
        for index in 0..1000 {
            file.push_str(&format!(
                "    def m{index}(self):\n        return ({index})\n"
            ));
        }
        let scanned = read(&file);
        assert!(scanned.text.is_some());
        assert!(scanned.visited <= head.len(), "{}", scanned.visited);
    }
}
