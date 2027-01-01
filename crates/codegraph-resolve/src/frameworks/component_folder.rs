//! The folder preference the component resolvers share (React, Astro and
//! Vue; upstream `component-folder.ts`, #3020): when a component name has
//! several definitions, the ones in the folder of the file that uses the
//! name, or in a folder below it, come first.
//!
//! The folder is compared whole. A bare prefix `src/ui` also held
//! `src/ui-kit/Widget.tsx`, so `src/ui/Card.tsx`'s `Widget` could land in
//! the sibling folder; and a file at the project root, whose folder is
//! empty, held every definition in the project, so its pick skipped the
//! rule that a name with several definitions and nothing to tell them apart
//! links nothing (#764). The Svelte resolver cut the folder at its `/`
//! already.

/// The candidates in `from_file`'s folder or a folder below it, in their
/// given order (upstream `inReferencingFolder`). A file at the project root
/// has no folder to prefer, so it gets none.
pub(crate) fn in_referencing_folder<'c, T>(
    from_file: &str,
    candidates: &'c [T],
    path_of: impl Fn(&T) -> &str,
) -> Vec<&'c T> {
    let Some(cut) = from_file.rfind('/') else {
        return Vec::new();
    };
    let folder = &from_file[..=cut];
    candidates
        .iter()
        .filter(|candidate| path_of(candidate).starts_with(folder))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream "compares folders whole, keeps folders below, and gives a
    /// root file none".
    #[test]
    fn compares_folders_whole_keeps_folders_below_and_gives_a_root_file_none() {
        let files = [
            "src/ui-kit/Widget.tsx",
            "src/ui/forms/Widget.tsx",
            "src/ui/Widget.tsx",
            "Widget.tsx",
        ];
        assert_eq!(
            in_referencing_folder("src/ui/Card.tsx", &files, |file| file),
            [&"src/ui/forms/Widget.tsx", &"src/ui/Widget.tsx"]
        );
        assert!(in_referencing_folder("App.tsx", &files, |file| file).is_empty());
    }
}
