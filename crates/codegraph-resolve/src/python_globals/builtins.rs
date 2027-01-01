//! Python builtins that may also be project declarations (upstream #3357).
//! The unconditional builtins remain in the resolver's original filter.
use crate::types::{RefView, ResolutionContext};
use codegraph_core::types::{EdgeKind, Language};
use std::collections::HashSet;
use std::sync::OnceLock;

/// PYTHON_BUILTIN_NAMES at 461a5d87, in the order of the upstream table.
const NAMES: &str = "
abs aiter all anext any ascii bin bool breakpoint bytearray bytes callable chr classmethod
compile complex delattr dict dir divmod enumerate eval exec filter float format frozenset
getattr globals hasattr hash help hex id input int isinstance issubclass iter len list
locals map max memoryview min next object oct open ord pow print property range repr
reversed round set setattr slice sorted staticmethod str sum super tuple type vars zip
__import__ Ellipsis NotImplemented exit quit copyright credits license BaseException
BaseExceptionGroup Exception ExceptionGroup GeneratorExit KeyboardInterrupt SystemExit
ArithmeticError FloatingPointError OverflowError ZeroDivisionError AssertionError
AttributeError BufferError EOFError ImportError ModuleNotFoundError LookupError IndexError
KeyError MemoryError NameError UnboundLocalError OSError EnvironmentError IOError
WindowsError BlockingIOError ChildProcessError ConnectionError BrokenPipeError
ConnectionAbortedError ConnectionRefusedError ConnectionResetError FileExistsError
FileNotFoundError InterruptedError IsADirectoryError NotADirectoryError PermissionError
ProcessLookupError TimeoutError ReferenceError RuntimeError NotImplementedError
PythonFinalizationError RecursionError StopAsyncIteration StopIteration SyntaxError
IndentationError TabError SystemError TypeError ValueError UnicodeError UnicodeDecodeError
UnicodeEncodeError UnicodeTranslateError Warning BytesWarning DeprecationWarning
EncodingWarning FutureWarning ImportWarning PendingDeprecationWarning ResourceWarning
RuntimeWarning SyntaxWarning UnicodeWarning UserWarning
";

#[derive(Debug)]
pub(super) struct Bindings {
    names: HashSet<String>,
    star: bool,
}

/// Filter a builtin only at its own spelling in code. A receiver or a
/// binding of that name in this module leaves the answer to the resolver.
pub(crate) fn unbound(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    static SET: OnceLock<HashSet<&str>> = OnceLock::new();
    if reference.language != Language::Python
        || reference.reference_kind == EdgeKind::Imports
        || !SET
            .get_or_init(|| NAMES.split_whitespace().collect())
            .contains(reference.reference_name.as_str())
    {
        return false;
    }
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(line) = usize::try_from(reference.line)
        .ok()
        .and_then(|l| l.checked_sub(1))
        .and_then(|i| facts.raw_line(i))
    else {
        return false;
    };
    let Some((before, tail)) = usize::try_from(reference.column)
        .ok()
        .and_then(|col| line.split_at_checked(col))
    else {
        return false;
    };
    if !tail.starts_with(&reference.reference_name) || before.trim_end().ends_with('.') {
        return false;
    }
    let scan = super::file_scan(&facts);
    let bindings = scan.builtins.get_or_init(|| {
        let mut names: HashSet<String> = context
            .get_nodes_in_file_shared(&reference.file_path)
            .iter()
            .map(|n| n.name.clone())
            .collect();
        names.extend(
            context
                .get_import_mappings_shared(&reference.file_path, Language::Python)
                .iter()
                .map(|m| m.local_name.clone()),
        );
        static STAR: OnceLock<regex::Regex> = OnceLock::new();
        let star = STAR
            .get_or_init(|| {
                regex::Regex::new(r"(?m)^[ \t]*from[ \t]+[\w.]+[ \t]+import[ \t(]*\*")
                    .expect("Python star import")
            })
            .is_match(facts.python_comment_free().0);
        Bindings { names, star }
    });
    !bindings.star
        && !bindings.names.contains(&reference.reference_name)
        && !super::scope::imports_for(reference, context)
            .iter()
            .any(|imp| imp.local_name == reference.reference_name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_conditional_names_match_the_upstream_builtin_table() {
        assert!(
            super::NAMES
                .split_whitespace()
                .eq(include_str!("../../tests/fixtures/python-builtin-names.txt").lines())
        );
    }
}
