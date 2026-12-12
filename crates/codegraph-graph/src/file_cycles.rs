//! Circular imports between files (upstream `src/graph/file-cycles.ts`,
//! #3099), read by more than one surface: `codegraph cycles` and the
//! viewer's map.
//!
//! `codegraph check` and `codegraph_check` keep their own walk
//! ([`crate::graph::GraphTraverser::find_circular_dependencies`]), which
//! reads every cross-file edge kind and reports one list per back edge.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use codegraph_core::collation::locale_compare;
use codegraph_store::Store;

/// The groups of files in `store`'s index that all reach each other through
/// imports ([`find_file_cycles`] over [`Store::file_import_pairs`]).
pub fn circular_imports(store: &Store) -> rusqlite::Result<Vec<Vec<String>>> {
    let pairs = store.file_import_pairs()?;
    Ok(
        find_file_cycles(pairs.iter().map(|(a, b)| (a.as_str(), b.as_str())))
            .into_iter()
            .map(|group| group.into_iter().map(str::to_string).collect())
            .collect(),
    )
}

/// The strongly connected components of a file import graph, each with more
/// than one file: groups of files that all reach each other through imports.
/// A group is not a path. Two files that import each other are a group of
/// two, and a 400-file knot is one group of 400, whatever the number of
/// distinct loops that run through it, which depends on the order they are
/// walked in.
///
/// `pairs` are `(importer, imported)`. Files are sorted inside a group by
/// UTF-16 code units, as JavaScript's `sort()` orders them, and groups by
/// size, then by first file, so the report does not depend on the order the
/// pairs come in.
pub fn find_file_cycles<'a, I>(pairs: I) -> Vec<Vec<&'a str>>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut all: HashSet<&str> = HashSet::new();
    for (source, target) in pairs {
        adjacency.entry(source).or_default().push(target);
        all.insert(source);
        all.insert(target);
    }
    // Deterministic iteration: SQLite's DISTINCT ordering is not a contract.
    for list in adjacency.values_mut() {
        list.sort_unstable_by(|a, b| utf16_order(a, b));
        list.dedup();
    }
    let mut nodes: Vec<&str> = all.into_iter().collect();
    nodes.sort_unstable_by(|a, b| utf16_order(a, b));
    let mut cycles: Vec<Vec<&str>> = tarjan(&nodes, |id| {
        adjacency.get(id).map(Vec::as_slice).unwrap_or(&[])
    })
    .into_iter()
    .filter(|component| component.len() > 1)
    .map(|mut component| {
        component.sort_unstable_by(|a, b| utf16_order(a, b));
        component
    })
    .collect();
    cycles.sort_by(|a, b| {
        a.len().cmp(&b.len()).then_with(|| {
            locale_compare(
                a.first().copied().unwrap_or(""),
                b.first().copied().unwrap_or(""),
            )
        })
    });
    cycles
}

/// JavaScript's default `sort()` order for strings: by UTF-16 code units.
fn utf16_order(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Tarjan's strongly connected components, iterative so a deep graph cannot
/// blow the stack. `edges_of` names a file's imports, borrowed for `'g`, the
/// files themselves for `'n`.
fn tarjan<'g, 'n: 'g, F>(nodes: &[&'n str], edges_of: F) -> Vec<Vec<&'n str>>
where
    F: Fn(&str) -> &'g [&'n str],
{
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut low: HashMap<&str, usize> = HashMap::new();
    let mut on_stack: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&'n str> = Vec::new();
    let mut out: Vec<Vec<&'n str>> = Vec::new();
    let mut counter = 0;

    for &start in nodes {
        if index.contains_key(start) {
            continue;
        }
        let mut work: Vec<(&'n str, &'g [&'n str], usize)> = vec![(start, edges_of(start), 0)];
        index.insert(start, counter);
        low.insert(start, counter);
        counter += 1;
        stack.push(start);
        on_stack.insert(start);

        while let Some(frame) = work.last_mut() {
            let (id, edges, at) = (frame.0, frame.1, frame.2);
            if at < edges.len() {
                let next = edges[at];
                frame.2 += 1;
                if !index.contains_key(next) {
                    index.insert(next, counter);
                    low.insert(next, counter);
                    counter += 1;
                    stack.push(next);
                    on_stack.insert(next);
                    work.push((next, edges_of(next), 0));
                } else if on_stack.contains(next) {
                    let value = low[id].min(index[next]);
                    low.insert(id, value);
                }
                continue;
            }
            work.pop();
            if low[id] == index[id] {
                let mut component = Vec::new();
                while let Some(popped) = stack.pop() {
                    on_stack.remove(popped);
                    component.push(popped);
                    if popped == id {
                        break;
                    }
                }
                out.push(component);
            }
            if let Some(parent) = work.last() {
                let value = low[parent.0].min(low[id]);
                low.insert(parent.0, value);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    //! Upstream `__tests__/file-cycles.test.ts`'s `findFileCycles` cases.
    use super::*;

    /// `"a>b"` as the pair `("a", "b")`.
    fn pairs<'a>(edges: &[&'a str]) -> Vec<(&'a str, &'a str)> {
        edges
            .iter()
            .map(|edge| edge.split_once('>').expect("an edge is source>target"))
            .collect()
    }

    #[test]
    fn finds_nothing_in_a_graph_with_no_loop_a_diamond_included() {
        assert!(find_file_cycles(pairs(&["a>b", "a>c", "b>d", "c>d"])).is_empty());
        assert!(find_file_cycles(Vec::new()).is_empty());
    }

    #[test]
    fn reports_a_knot_once_with_every_file_in_it() {
        // a>b>a is a loop and so is a>c>b>a. A walk meets b first and has
        // nothing left to do at c>b, so it reported a>b and left c out.
        assert_eq!(
            find_file_cycles(pairs(&["a>b", "b>a", "a>c", "c>b"])),
            [["a", "b", "c"]]
        );
        // Two loops through one file are one group, however many ways round
        // there are.
        assert_eq!(
            find_file_cycles(pairs(&["a>b", "b>a", "a>c", "c>a"])),
            [["a", "b", "c"]]
        );
    }

    #[test]
    fn keeps_separate_knots_apart_smallest_first_and_leaves_out_the_files_between() {
        assert_eq!(
            find_file_cycles(pairs(&["p>q", "q>r", "r>p", "q>x", "x>a", "a>b", "b>a"])),
            [vec!["a", "b"], vec!["p", "q", "r"]]
        );
    }

    #[test]
    fn gives_the_same_report_for_the_pairs_in_any_order() {
        let edges = pairs(&["a>b", "b>c", "c>a", "d>e", "e>d", "c>d"]);
        let mut reversed = edges.clone();
        reversed.reverse();
        assert_eq!(find_file_cycles(reversed), find_file_cycles(edges.clone()));
        // A pair given twice changes nothing.
        let mut doubled = edges.clone();
        doubled.extend(edges.iter().copied());
        assert_eq!(find_file_cycles(doubled), find_file_cycles(edges));
    }

    #[test]
    fn orders_groups_of_one_size_by_their_first_file_as_the_locale_does() {
        // Byte order puts `B` before `a`; the locale puts `a` first.
        assert_eq!(
            find_file_cycles(pairs(&["B>C", "C>B", "a>z", "z>a"])),
            [["a", "z"], ["B", "C"]]
        );
    }

    #[test]
    fn sorts_a_group_by_utf16_code_units_as_javascript_does() {
        // U+FF41 is one UTF-16 code unit, 0xFF41; U+1F600 is the surrogate
        // pair 0xD83D 0xDE00, so it sorts first. In UTF-8 bytes U+FF41
        // (EF BD 81) comes before U+1F600 (F0 9F 98 80).
        assert_eq!(
            find_file_cycles(pairs(&["src/ａ.ts>src/😀.ts", "src/😀.ts>src/ａ.ts"])),
            [["src/😀.ts", "src/ａ.ts"]]
        );
    }

    // Moved from the viewer's map with the pass itself.
    #[test]
    fn tarjan_finds_cycles_iteratively() {
        let adjacency: HashMap<&str, Vec<&str>> = [
            ("a", vec!["b"]),
            ("b", vec!["c"]),
            ("c", vec!["a"]),
            ("d", vec!["a"]),
        ]
        .into_iter()
        .collect();
        let nodes = vec!["a", "b", "c", "d"];
        let empty: Vec<&str> = Vec::new();
        let mut components = tarjan(&nodes, |id| {
            adjacency.get(id).map(Vec::as_slice).unwrap_or(&empty)
        });
        for c in &mut components {
            c.sort_unstable();
        }
        assert!(components.contains(&vec!["a", "b", "c"]));
        assert!(components.contains(&vec!["d"]));
    }

    #[test]
    fn walks_a_chain_deeper_than_the_call_stack() {
        let length = 200_000;
        let names: Vec<String> = (0..=length).map(|i| format!("f{i}")).collect();
        let mut chain: Vec<(&str, &str)> = names
            .windows(2)
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        chain.push((names[length].as_str(), names[0].as_str()));
        let cycles = find_file_cycles(chain);
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].len(), length + 1);
    }
}
