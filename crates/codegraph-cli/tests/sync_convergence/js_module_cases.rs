//! The JS-family module cases of the plan's PR-JSMOD1: a component's import
//! and a scoped package a `tsconfig` path maps (upstream `4f3eaf33` #2528,
//! `sync-module-importers.test.ts`), a Vue project's `@/` barrel (`986de95c`
//! #2633), a module read from a `baseUrl` or a rooted path that appears
//! after its importers (`de3eb71d` #2649, `aa016926` #2740), the nearest
//! config's `baseUrl` and the order of `paths` edited, a barrel's
//! re-exports edited (`041db101` #2526, `951d575e` #2685), and a module
//! that imports and exports nothing gaining an export and losing it.
//! `cases.rs` re-exports them, so `main.rs` registers them in its `matrix!`
//! list like the rest.

use std::sync::LazyLock;

use codegraph_core::types::Language;

use crate::{Case, Change};

// ----- 4f3eaf33 (#2528) -----------------------------------------------------

const SCOPED_TSCONFIG: &str = "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@acme/common\":[\"./packages/common/src/index.ts\"]}}}";

/// The module a scoped package's `tsconfig` path names appears after the
/// file importing the package was indexed: the import, which waits under
/// the package's last segment, links the module's file, and the call
/// through it the function the module passes on.
pub fn typescript_scoped_package_module_appears_after_its_importer() -> Case {
    Case::new(Change::AddImportTarget, &[Language::TypeScript])
        .file("package.json", "{\"name\":\"app\"}")
        .file("tsconfig.json", SCOPED_TSCONFIG)
        .file(
            "packages/common/src/debounce.ts",
            "export function debounce(fn: () => void) { return fn; }\n",
        )
        .file(
            "apps/web/src/search.ts",
            "import { debounce } from '@acme/common';\nexport const run = debounce(() => {});\n",
        )
        .write(
            "packages/common/src/index.ts",
            "export * from './debounce';\n",
        )
        .edge_after(
            "file:apps/web/src/search.ts",
            "imports",
            "file:packages/common/src/index.ts",
        )
        .edge_after(
            "constant run",
            "calls",
            "function debounce @packages/common/src/debounce.ts",
        )
}

/// A component's import target appears after the components were indexed:
/// each component's import links the module's file.
pub fn component_import_target_appears() -> Case {
    Case::new(
        Change::AddImportTarget,
        &[Language::Vue, Language::Svelte, Language::Astro],
    )
    .file("package.json", "{\"name\":\"app\"}")
    .file(
        "src/components/Card.vue",
        "<script setup lang=\"ts\">\nimport { format } from '../lib/util';\nconst title = format('x');\n</script>\n<template><div>{{ title }}</div></template>\n",
    )
    .file(
        "src/components/Badge.svelte",
        "<script lang=\"ts\">\n  import { format } from '../lib/util';\n  const label = format('y');\n</script>\n<span>{label}</span>\n",
    )
    .file(
        "src/pages/index.astro",
        "---\nimport { format } from '../lib/util';\nconst heading = format('z');\n---\n<h1>{heading}</h1>\n",
    )
    .write(
        "src/lib/util.ts",
        "export function format(s: string) { return s; }\n",
    )
    .edge_after(
        "file:src/components/Card.vue",
        "imports",
        "file:src/lib/util.ts",
    )
    .edge_after(
        "file:src/components/Badge.svelte",
        "imports",
        "file:src/lib/util.ts",
    )
    .edge_after(
        "file:src/pages/index.astro",
        "imports",
        "file:src/lib/util.ts",
    )
}

/// An import of the importing file's own folder (`.`) and of the one above
/// (`..`), whose module appears after them: neither waits under a key an
/// added file gives, so each is resolved again where it is written.
pub fn typescript_folder_index_appears_beside_and_above_its_importers() -> Case {
    Case::new(Change::AddImportTarget, &[Language::TypeScript])
        .file("package.json", "{\"name\":\"app\"}")
        .file(
            "src/components/Panel.ts",
            "import { Button } from '.';\nexport function panel() { return Button(); }\n",
        )
        .file(
            "src/components/inner/Card.ts",
            "import { Button } from '..';\nexport function card() { return Button(); }\n",
        )
        .file(
            "src/other/Button.ts",
            "export function Button() { return 2; }\n",
        )
        .write(
            "src/components/index.ts",
            "export function Button() { return 1; }\n",
        )
        .edge_after(
            "file:src/components/Panel.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "file:src/components/inner/Card.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "function card",
            "calls",
            "function Button @src/components/index.ts",
        )
}

/// The upstream `TS` tree of `sync-module-importers.test.ts`: an `index.ts`
/// re-exporting under the same name and under another, barrels passing it
/// on in turn (an outer `index.ts`, a module passing one name on, read
/// through a namespace import), imported from Vue components too (one beside
/// it, as `.`), and through a scoped package a `tsconfig` path maps to it.
const MODULE_IMPORTERS: [(&str, &str); 13] = [
    ("package.json", "{\"name\":\"app\"}"),
    (
        "tsconfig.json",
        "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@app/widgets\":[\"./src/components/index.ts\"]}}}",
    ),
    (
        "src/View.vue",
        "<script setup lang=\"ts\">\nimport { Button } from './components';\nconst label = Button();\n</script>\n<template><div>{{ label }}</div></template>\n",
    ),
    (
        "src/aliased.ts",
        "import { Button } from '@app/widgets';\nexport function aliased() { return Button(); }\n",
    ),
    (
        "src/components/Panel.vue",
        "<script setup lang=\"ts\">\nimport { Button } from '.';\nconst inner = Button();\n</script>\n<template><div>{{ inner }}</div></template>\n",
    ),
    (
        "src/components/Button.ts",
        "export function Button() { return 1; }\n",
    ),
    (
        "src/components/Icon.ts",
        "export function BaseIcon() { return 2; }\n",
    ),
    (
        "src/components/index.ts",
        "export { Button } from './Button';\nexport { BaseIcon as Icon } from './Icon';\n",
    ),
    (
        "src/app.ts",
        "import { Button, Icon } from './components';\nexport function render() { return [Button(), Icon()]; }\n",
    ),
    (
        "src/ui/index.ts",
        "export * from '../components';\nexport { Icon as UiIcon } from '../components';\n",
    ),
    (
        "src/page.ts",
        "import { Button, UiIcon } from './ui';\nexport function page() { return [Button(), UiIcon()]; }\n",
    ),
    (
        "src/kit.ts",
        "export { Button as KitButton } from './components';\n",
    ),
    (
        "src/screen.ts",
        "import * as kit from './kit';\nexport function screen() { return kit.KitButton(); }\n",
    ),
];

const MODULE_IMPORTERS_BARREL: &str = "src/components/index.ts";

fn module_importers(change: Change, with_barrel: bool) -> Case {
    let mut case = Case::new(change, &[Language::TypeScript, Language::Vue]);
    for (path, contents) in MODULE_IMPORTERS {
        if with_barrel || path != MODULE_IMPORTERS_BARREL {
            case = case.file(path, contents);
        }
    }
    case
}

fn module_importers_barrel() -> &'static str {
    MODULE_IMPORTERS
        .iter()
        .find(|(path, _)| *path == MODULE_IMPORTERS_BARREL)
        .map(|(_, contents)| *contents)
        .expect("the barrel is in the tree")
}

/// "when it is deleted": every importer of the barrel, a Vue component's
/// and the scoped alias's too, converges with a fresh index of the tree
/// without it.
pub fn module_importers_of_a_barrel_converge_when_it_is_deleted() -> Case {
    module_importers(Change::DeleteImportedModule, true)
        .remove(MODULE_IMPORTERS_BARREL)
        .edge_before(
            "file:src/View.vue",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_before(
            "file:src/aliased.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_before(
            "file:src/ui/index.ts",
            "imports",
            "file:src/components/index.ts",
        )
}

/// "when it comes back after it was deleted".
pub fn module_importers_of_a_barrel_converge_when_it_comes_back() -> Case {
    module_importers(Change::AddImportTarget, true)
        .remove(MODULE_IMPORTERS_BARREL)
        .then()
        .write(MODULE_IMPORTERS_BARREL, module_importers_barrel())
        .edge_after(
            "file:src/components/Panel.vue",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "file:src/aliased.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "function render",
            "calls",
            "function BaseIcon @src/components/Icon.ts",
        )
}

/// "when it appears after its importers were bound without it".
pub fn module_importers_of_a_barrel_converge_when_it_appears() -> Case {
    module_importers(Change::AddImportTarget, false)
        .write(MODULE_IMPORTERS_BARREL, module_importers_barrel())
        .edge_after(
            "file:src/View.vue",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "file:src/aliased.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "function page",
            "calls",
            "function BaseIcon @src/components/Icon.ts",
        )
        .edge_after(
            "function screen",
            "calls",
            "function Button @src/components/Button.ts",
        )
}

// ----- 986de95c (#2633) -----------------------------------------------------

const VUE_BARREL_PACKAGE: &str = "{\"name\":\"app\",\"dependencies\":{\"vue\":\"^3\"}}";
const VUE_BARREL_TSCONFIG: &str =
    "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"@/*\":[\"src/*\"]}}}";
const VUE_BARREL: &str = "export const VERSION = 1;\nexport * from './Button';\n";

fn vue_barrel_base(change: Change) -> Case {
    Case::new(change, &[Language::TypeScript])
        .file("package.json", VUE_BARREL_PACKAGE)
        .file("tsconfig.json", VUE_BARREL_TSCONFIG)
        .file(
            "src/components/Button.ts",
            "export function Button() { return 1; }\n",
        )
        .file(
            "src/views/page.ts",
            "import { Button } from '@/components';\nexport function page() { return Button(); }\n",
        )
}

/// "when the barrel is added after its importers": in a Vue project the
/// import of `@/components` links the barrel's file, which sync follows to
/// the call through it.
pub fn vue_project_barrel_is_added_after_its_importers() -> Case {
    vue_barrel_base(Change::AddImportTarget)
        .write("src/components/index.ts", VUE_BARREL)
        .edge_after(
            "file:src/views/page.ts",
            "imports",
            "file:src/components/index.ts",
        )
        .edge_after(
            "function page",
            "calls",
            "function Button @src/components/Button.ts",
        )
}

/// "when the barrel is deleted".
pub fn vue_project_barrel_is_deleted() -> Case {
    vue_barrel_base(Change::DeleteImportedModule)
        .file("src/components/index.ts", VUE_BARREL)
        .remove("src/components/index.ts")
        .edge_before(
            "file:src/views/page.ts",
            "imports",
            "file:src/components/index.ts",
        )
}

// ----- de3eb71d (#2649) and aa016926 (#2740) --------------------------------

const BASE_URL_IMPORTERS: [(&str, &str); 6] = [
    (
        "package.json",
        "{\"name\":\"late-app\",\"dependencies\":{\"react\":\"^18\"}}",
    ),
    (
        "jsconfig.json",
        "{\"compilerOptions\":{\"baseUrl\":\"src\"}}",
    ),
    (
        "src/call.js",
        "import runIt from 'handlers/run';\nexport function go() { return runIt(); }\n",
    ),
    (
        "src/draw.js",
        "import { Widget as W } from 'widgets/Widget';\nexport function paint() { return new W(); }\n",
    ),
    (
        "src/read.js",
        "import { store } from 'state/store';\nexport function read(k) { return store.get(k); }\n",
    ),
    (
        "src/use-config.js",
        "import config from 'config';\nexport const port = config.port;\n",
    ),
];

const BASE_URL_MODULES: [(&str, &str); 4] = [
    (
        "src/handlers/run.js",
        "export default function handle() { return 1; }\n",
    ),
    ("src/widgets/Widget.js", "export class Widget {}\n"),
    (
        "src/state/store.js",
        "export const store = { get(k) { return k; } };\n",
    ),
    (
        "src/config.js",
        "const config = { port: 3000 };\nexport default config;\n",
    ),
];

fn base_url_importers(change: Change) -> Case {
    let mut case = Case::new(change, &[Language::JavaScript]);
    for (path, contents) in BASE_URL_IMPORTERS {
        case = case.file(path, contents);
    }
    case
}

/// "matches a fresh index of the same files": the modules the importers
/// read from `baseUrl` (a default import, an aliased import, a member of a
/// named import, a one-segment module) appear after them.
pub fn javascript_modules_read_from_base_url_appear_after_their_importers() -> Case {
    let mut case = base_url_importers(Change::AddImportTarget);
    for (path, contents) in BASE_URL_MODULES {
        case = case.write(path, contents);
    }
    case.edge_after(
        "function go",
        "calls",
        "function handle @src/handlers/run.js",
    )
    .edge_after(
        "function paint",
        "instantiates",
        "class Widget @src/widgets/Widget.js",
    )
    .edge_after("file:src/use-config.js", "imports", "file:src/config.js")
}

/// "matches a fresh index when an edit gives the module what its importers
/// import": the modules were placeholders.
pub fn javascript_modules_read_from_base_url_gain_what_their_importers_import() -> Case {
    let mut case = base_url_importers(Change::RenameSymbol);
    for (path, _) in BASE_URL_MODULES {
        case = case.file(path, "export const placeholder = 1;\n");
    }
    for (path, contents) in BASE_URL_MODULES {
        case = case.write(path, contents);
    }
    case.edge_after(
        "function go",
        "calls",
        "function handle @src/handlers/run.js",
    )
}

/// "matches a fresh index for rooted imports the app maps through paths".
pub fn javascript_rooted_modules_appear_after_their_importers() -> Case {
    Case::new(Change::AddImportTarget, &[Language::JavaScript])
        .file(
            "package.json",
            "{\"name\":\"late-rooted-app\",\"dependencies\":{\"react\":\"^18\"}}",
        )
        .file(
            "html5/tsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\".\",\"paths\":{\"/*\":[\"*\"]}}}",
        )
        .file(
            "html5/imports/call.js",
            "import runIt from '/imports/handlers/run';\nexport function go() { return runIt(); }\n",
        )
        .file(
            "html5/imports/draw.js",
            "import { Widget as W } from '/imports/widgets/Widget';\nexport function paint() { return new W(); }\n",
        )
        .write(
            "html5/imports/handlers/run.js",
            "export default function handle() { return 1; }\n",
        )
        .write("html5/imports/widgets/Widget.js", "export class Widget {}\n")
        .edge_after(
            "function go",
            "calls",
            "function handle @html5/imports/handlers/run.js",
        )
        .edge_after(
            "function paint",
            "instantiates",
            "class Widget @html5/imports/widgets/Widget.js",
        )
}

const TWO_FORMATS: [(&str, &str); 4] = [
    ("package.json", "{\"name\":\"root\"}"),
    (
        "app/src/utils/format.js",
        "export function formatDate(d) {\n  return String(d);\n}\n",
    ),
    (
        "app/lib/utils/format.js",
        "export function formatDate(d) {\n  return d.toISOString();\n}\n",
    ),
    (
        "app/src/views/page.js",
        "import { formatDate } from 'utils/format';\nexport function page() { return formatDate(new Date()); }\n",
    ),
];

fn two_formats() -> Case {
    let mut case = Case::new(Change::ControlFile, &[Language::JavaScript]);
    for (path, contents) in TWO_FORMATS {
        case = case.file(path, contents);
    }
    case
}

/// The nearest config's `baseUrl` moves from `src` to `lib`: the unchanged
/// importer now reads `utils/format` from `lib`.
pub fn javascript_nearest_config_base_url_moves() -> Case {
    two_formats()
        .file(
            "app/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\"}}",
        )
        .write(
            "app/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"lib\"}}",
        )
        .edge_before(
            "function page",
            "calls",
            "function formatDate @app/src/utils/format.js",
        )
        .edge_after(
            "function page",
            "calls",
            "function formatDate @app/lib/utils/format.js",
        )
}

/// A `baseUrl`-only config appears beside an importer that read nothing
/// from one, and the other direction.
pub fn javascript_base_url_only_config_appears() -> Case {
    two_formats()
        .write(
            "app/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\"}}",
        )
        .edge_after(
            "file:app/src/views/page.js",
            "imports",
            "file:app/src/utils/format.js",
        )
}

/// The other direction: the config goes.
pub fn javascript_base_url_only_config_goes() -> Case {
    two_formats()
        .file(
            "app/jsconfig.json",
            "{\"compilerOptions\":{\"baseUrl\":\"src\"}}",
        )
        .remove("app/jsconfig.json")
        .edge_before(
            "file:app/src/views/page.js",
            "imports",
            "file:app/src/utils/format.js",
        )
}

const ORDERED_PATHS_A: &str = "{\"compilerOptions\":{\"baseUrl\":\"./src\",\"paths\":{\"@x/*/index\":[\"widgets/*/index\"],\"@x/*\":[\"lib/*\"]}}}";
const ORDERED_PATHS_B: &str = "{\"compilerOptions\":{\"baseUrl\":\"./src\",\"paths\":{\"@x/*\":[\"lib/*\"],\"@x/*/index\":[\"widgets/*/index\"]}}}";

fn ordered_paths(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ControlFile, &[Language::TypeScript])
        .file("package.json", "{\"name\":\"app\"}")
        .file("tsconfig.json", before)
        .file(
            "src/widgets/button/index.ts",
            "export function press(): number { return 1; }\n",
        )
        .file(
            "src/lib/button/index.ts",
            "export function press(): number { return 2; }\n",
        )
        .file(
            "src/main.ts",
            "import { press } from '@x/button/index';\nexport function go(): number { return press(); }\n",
        )
        .write("tsconfig.json", after)
}

/// Only the order of two `paths` patterns of one prefix changes: the
/// unchanged importer follows the one now declared first.
pub fn typescript_paths_declaration_order_swaps() -> Case {
    ordered_paths(ORDERED_PATHS_A, ORDERED_PATHS_B)
        .edge_before(
            "function go",
            "calls",
            "function press @src/widgets/button/index.ts",
        )
        .edge_after(
            "function go",
            "calls",
            "function press @src/lib/button/index.ts",
        )
}

/// And back.
pub fn typescript_paths_declaration_order_swaps_back() -> Case {
    ordered_paths(ORDERED_PATHS_B, ORDERED_PATHS_A)
        .edge_before(
            "function go",
            "calls",
            "function press @src/lib/button/index.ts",
        )
        .edge_after(
            "function go",
            "calls",
            "function press @src/widgets/button/index.ts",
        )
}

// ----- bf6995e9 (#2674) -----------------------------------------------------

const JS_TS_IMPORTER: &str =
    "import { slugify } from './helpers';\nexport function title(text) { return slugify(text); }\n";
const JS_TWIN: &str = "export function slugify(text) { return text; }\n";
const TS_TWIN: &str = "export function slugify(text: string): string { return text; }\n";

/// A JavaScript file's import of `./helpers` reads `helpers.ts`; a
/// `helpers.js` appears beside it, which a JavaScript import tries first.
pub fn javascript_import_of_a_typescript_module_meets_a_javascript_twin() -> Case {
    Case::new(
        Change::AddImportTarget,
        &[Language::JavaScript, Language::TypeScript],
    )
    .file("lib/index.js", JS_TS_IMPORTER)
    .file("lib/helpers.ts", TS_TWIN)
    .write("lib/helpers.js", JS_TWIN)
    .edge_before(
        "function title",
        "calls",
        "function slugify @lib/helpers.ts",
    )
    .edge_after(
        "function title",
        "calls",
        "function slugify @lib/helpers.js",
    )
    .no_edge_after(
        "function title",
        "calls",
        "function slugify @lib/helpers.ts",
    )
}

/// The other direction: the JavaScript twin goes, and the import reads the
/// TypeScript module again.
pub fn javascript_import_of_a_typescript_module_loses_its_javascript_twin() -> Case {
    Case::new(
        Change::DeleteImportedModule,
        &[Language::JavaScript, Language::TypeScript],
    )
    .file("lib/index.js", JS_TS_IMPORTER)
    .file("lib/helpers.ts", TS_TWIN)
    .file("lib/helpers.js", JS_TWIN)
    .remove("lib/helpers.js")
    .edge_after(
        "function title",
        "calls",
        "function slugify @lib/helpers.ts",
    )
}

// ----- 8651990a (#2792) -----------------------------------------------------

/// A module imported under a trailing slash, a `.` segment, a doubled slash
/// and a `..` segment, and a workspace member's `@acme/ui/`, appears after
/// its importers: each spelling links it, as a fresh index does.
pub fn typescript_module_imported_under_other_spellings_appears() -> Case {
    Case::new(Change::AddImportTarget, &[Language::TypeScript])
        .file(
            "package.json",
            "{\"name\":\"root\",\"private\":true,\"workspaces\":[\"packages/*\"]}",
        )
        .file(
            "src/TrailingSlash.ts",
            "import { Legend } from '@/widgets/Chart/';\nexport function trailing() { return Legend(); }\n",
        )
        .file(
            "src/DotSegment.ts",
            "import { Legend } from 'src/widgets/./Chart';\nexport function dot() { return Legend(); }\n",
        )
        .file(
            "src/DoubleSlash.ts",
            "import { Legend } from '@/widgets//Chart';\nexport function double() { return Legend(); }\n",
        )
        .file(
            "src/DotDot.ts",
            "import { Legend } from '@/other/../widgets/Chart';\nexport function dotdot() { return Legend(); }\n",
        )
        .file("src/other/x.ts", "export const x = 1;\n")
        .file("packages/ui/package.json", "{\"name\":\"@acme/ui\"}")
        .file(
            "packages/app/src/Member.ts",
            "import { Legend } from '@acme/ui/';\nexport function member() { return Legend(); }\n",
        )
        .write(
            "src/widgets/Chart/index.ts",
            "export function Legend() { return 1; }\n",
        )
        .write(
            "packages/ui/index.ts",
            "export function Legend() { return 3; }\n",
        )
        .edge_after(
            "function trailing",
            "calls",
            "function Legend @src/widgets/Chart/index.ts",
        )
        .edge_after(
            "function dotdot",
            "calls",
            "function Legend @src/widgets/Chart/index.ts",
        )
        .edge_after(
            "function member",
            "calls",
            "function Legend @packages/ui/index.ts",
        )
}

// ----- 041db101 (#2526) and 951d575e (#2685) --------------------------------

const STAR_BARREL_BEFORE: &str = "export * from './a';\n";
const STAR_BARREL_AFTER: &str = "export * from './a';\nexport * from './b';\n";

fn star_barrel(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/a.ts", "export function alpha() { return 1; }\n")
        .file("src/b.ts", "export function beta() { return 2; }\n")
        .file("src/elsewhere.ts", "export function beta() { return 3; }\n")
        .file("src/index.ts", before)
        .file(
            "src/use.ts",
            "import { beta } from './index';\nexport function use() { return beta(); }\n",
        )
        .write("src/index.ts", after)
}

/// A barrel gains an `export *` line: the unchanged importer's name binds
/// through it, and the barrel imports the new module.
pub fn typescript_barrel_gains_an_export_star_line() -> Case {
    star_barrel(STAR_BARREL_BEFORE, STAR_BARREL_AFTER)
        .edge_after("function use", "calls", "function beta @src/b.ts")
        .edge_after("file:src/index.ts", "imports", "file:src/b.ts")
}

/// And loses it.
pub fn typescript_barrel_loses_an_export_star_line() -> Case {
    star_barrel(STAR_BARREL_AFTER, STAR_BARREL_BEFORE)
        .edge_before("function use", "calls", "function beta @src/b.ts")
        .edge_before("file:src/index.ts", "imports", "file:src/b.ts")
}

fn renamed_forward(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/card.ts", "export function Card() { return 1; }\n")
        .file("src/b.ts", "export function B() { return 2; }\n")
        .file("src/c.ts", "export function C() { return 3; }\n")
        .file("src/index.ts", before)
        .file(
            "src/use.ts",
            "import { B, C } from './index';\nexport function useB() { return B(); }\nexport function useC() { return C(); }\n",
        )
        .write("src/index.ts", after)
}

/// A renamed forward changes from `Card as B` to `Card as C`: `C()` through
/// the barrel moves to `Card`, `B()` back to its namesake by name.
pub fn typescript_renamed_forward_changes_its_name() -> Case {
    renamed_forward(
        "export { Card as B } from './card';\n",
        "export { Card as C } from './card';\n",
    )
    .edge_before("function useB", "calls", "function Card")
    .edge_after("function useC", "calls", "function Card")
    .no_edge_after("function useB", "calls", "function Card")
}

/// "moves to the module once it appears, as a fresh index has it": a
/// barrel's `export { Provider } from './context'` binds a namesake by name
/// while the module is missing, and the module once it is there.
pub fn typescript_named_reexport_module_appears() -> Case {
    Case::new(Change::AddImportTarget, &[Language::TypeScript])
        .file(
            "package.json",
            "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"react\":\"^18\",\"lodash\":\"^4\"}}",
        )
        .file(
            "src/table/context/index.ts",
            "export { Provider } from './context';\n",
        )
        .file("src/grid/context.ts", "export const Provider = 3;\n")
        .write("src/table/context/context.tsx", "export const Provider = 1;\n")
        .edge_after(
            "file:src/table/context/index.ts",
            "imports",
            "constant Provider @src/table/context/context.tsx",
        )
        .no_edge_after(
            "file:src/table/context/index.ts",
            "imports",
            "constant Provider @src/grid/context.ts",
        )
}

/// "follows a module that passes the name on itself", edited: the inner
/// barrel re-points `Button` from one module to another, and the outer
/// barrel's own `export { Button } from './inner'` follows it.
pub fn typescript_reexport_follows_an_inner_barrel_that_repoints_the_name() -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/kit/index.ts", "export { Button } from './inner';\n")
        .file(
            "src/kit/inner.ts",
            "export { Button } from './button/button';\n",
        )
        .file(
            "src/kit/button/button.tsx",
            "export function Button() {\n  return null;\n}\n",
        )
        .file(
            "src/kit/button/legacy.tsx",
            "export function Button() {\n  return 1;\n}\n",
        )
        .write(
            "src/kit/inner.ts",
            "export { Button } from './button/legacy';\n",
        )
        .edge_before(
            "file:src/kit/index.ts",
            "imports",
            "function Button @src/kit/button/button.tsx",
        )
        .edge_after(
            "file:src/kit/index.ts",
            "imports",
            "function Button @src/kit/button/legacy.tsx",
        )
}

/// 501 failed imports in one file whose name ends like the barrel's
/// folder, more than sync's failed-import retry looks up by one name tail.
static NOISY_COMPONENTS: LazyLock<String> = LazyLock::new(|| {
    (0..501)
        .map(|i| format!("import {{ x{i} }} from 'vendor{i}/components';\n"))
        .collect()
});

/// A barrel appears whose folder's name is as common among failed imports
/// as `components` is in a large project: its importer still binds through
/// it.
pub fn typescript_barrel_appears_past_a_noisy_name_tail() -> Case {
    Case::new(Change::AddImportTarget, &[Language::TypeScript])
        .file("package.json", "{\"name\":\"app\"}")
        .file("src/vendored.ts", NOISY_COMPONENTS.as_str())
        .file(
            "src/components/Button.ts",
            "export function Button() { return 1; }\n",
        )
        .file("src/elsewhere/Button.ts", "export function Button() { return 2; }\n")
        .file(
            "src/app.ts",
            "import { Button } from './components';\nexport function render() { return Button(); }\n",
        )
        .write(
            "src/components/index.ts",
            "export { Button } from './Button';\n",
        )
        .edge_after(
            "function render",
            "calls",
            "function Button @src/components/Button.ts",
        )
        .edge_after(
            "file:src/components/index.ts",
            "imports",
            "file:src/components/Button.ts",
        )
}

/// 501 failed imports in one file of the name a barrel of barrels passes
/// on, more than sync's retry looks up by one name: the inner barrel
/// re-points the name, and the importer of the outer barrel follows it
/// through both, as a fresh index binds it.
static NOISY_BUTTONS: LazyLock<String> = LazyLock::new(|| {
    (0..501)
        .map(|i| format!("import {{ Button as B{i} }} from 'vendor{i}';\n"))
        .collect()
});

pub fn typescript_barrel_of_barrels_repoints_a_name_past_a_noisy_name() -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("package.json", "{\"name\":\"app\"}")
        .file("src/vendored.ts", NOISY_BUTTONS.as_str())
        .file(
            "src/components/Button.ts",
            "export function Button() { return 1; }\n",
        )
        .file(
            "src/components/Other.ts",
            "export function Button() { return 2; }\n",
        )
        .file(
            "src/components/index.ts",
            "export { Button } from './Button';\n",
        )
        .file("src/ui/index.ts", "export * from '../components';\n")
        .file(
            "src/app.ts",
            "import { Button } from './ui';\nexport function render() { return Button(); }\n",
        )
        .write(
            "src/components/index.ts",
            "export { Button } from './Other';\n",
        )
        .edge_before(
            "function render",
            "calls",
            "function Button @src/components/Button.ts",
        )
        .edge_after(
            "function render",
            "calls",
            "function Button @src/components/Other.ts",
        )
}

// ----- bff60e89 (#3353) -----------------------------------------------------

fn namespace_by_name(barrel_before: &'static str, barrel_after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("schemas.ts", "export function ipv4() { return 1; }\n")
        .file("other.ts", "export function ipv4() { return 2; }\n")
        .file("index3.ts", barrel_before)
        .file(
            "d.ts",
            "import { ns3 } from './index3';\nexport function fd() { return ns3.ipv4(); }\n",
        )
        .write("index3.ts", barrel_after)
}

/// A namespace a barrel hands on by name, `export * as ns3 from`, comes to
/// name another module: the unchanged importer's `ns3.ipv4()` follows it.
pub fn typescript_namespace_reexport_repoints_its_module() -> Case {
    namespace_by_name(
        "export * as ns3 from './schemas';\n",
        "export * as ns3 from './other';\n",
    )
    .edge_before("function fd", "calls", "function ipv4 @schemas.ts")
    .edge_after("function fd", "calls", "function ipv4 @other.ts")
}

/// The same through zod's form, a namespace import the barrel exports by
/// clause.
pub fn typescript_namespace_import_exported_by_clause_repoints_its_module() -> Case {
    namespace_by_name(
        "import * as ns3 from './schemas';\nexport { ns3 };\n",
        "import * as ns3 from './other';\nexport { ns3 };\n",
    )
    .edge_before("function fd", "calls", "function ipv4 @schemas.ts")
    .edge_after("function fd", "calls", "function ipv4 @other.ts")
}

/// An `export *` barrel's lines swap places: the module's own export still
/// answers before the object's member, in either order.
pub fn typescript_export_star_lines_swap_around_an_objects_member() -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file(
            "fx/deaf.ts",
            "export const DEAF = {\n  log: async () => undefined,\n  mark: async () => undefined,\n}\n",
        )
        .file(
            "fx/mark.ts",
            "export const mark = (entry: unknown): string => String(entry)\n",
        )
        .file(
            "fx/index.ts",
            "export * from './deaf'\nexport * from './mark'\n",
        )
        .file(
            "c.ts",
            "import { mark } from './fx'\nexport function useNamed() { return mark(1) }\n",
        )
        .write(
            "fx/index.ts",
            "export * from './mark'\nexport * from './deaf'\n",
        )
        .edge_before("function useNamed", "calls", "function mark @fx/mark.ts")
        .edge_after("function useNamed", "calls", "function mark @fx/mark.ts")
}

// ----- G24: an imported binding handed on under another name ---------------

fn aliased_binding(barrel_before: &'static str, barrel_after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/card.ts", "export function Card() { return 1; }\n")
        .file("src/other.ts", "export function Card() { return 2; }\n")
        .file("src/app.ts", "export function AppCard() { return 3; }\n")
        .file("src/index.ts", barrel_before)
        .file(
            "src/main.ts",
            "import { AppCard } from './index';\nexport function main() { return AppCard(); }\n",
        )
        .write("src/index.ts", barrel_after)
}

/// The barrel's import of the binding it hands on comes to name another
/// module: the unchanged importer's `AppCard()` follows it.
pub fn typescript_aliased_imported_binding_repoints_its_module() -> Case {
    aliased_binding(
        "import { Card } from './card';\nexport { Card as AppCard };\n",
        "import { Card } from './other';\nexport { Card as AppCard };\n",
    )
    .edge_before("function main", "calls", "function Card @src/card.ts")
    .edge_after("function main", "calls", "function Card @src/other.ts")
}

/// The barrel stops handing the binding on: `AppCard()` falls back to its
/// namesake by name, as a fresh index binds it.
pub fn typescript_aliased_imported_binding_stops_being_handed_on() -> Case {
    aliased_binding(
        "import { Card } from './card';\nexport { Card as AppCard };\n",
        "import { Card } from './card';\nexport { Card };\n",
    )
    .edge_before("function main", "calls", "function Card @src/card.ts")
    .no_edge_after("function main", "calls", "function Card @src/card.ts")
}

// ----- a module that imports and exports nothing ------------------------------

const SIDE_EFFECT_MODULE: &str = "import { reg } from './reg';\nreg();\n";
const SIDE_EFFECT_MODULE_EXPORTING: &str =
    "import { reg } from './reg';\nreg();\nexport function fxName() { return 1; }\n";

/// A module a barrel's `export *` and a side-effect import name, which
/// imports and runs code, changes from `before` to `after`; an unchanged
/// file imports `fxName` through the barrel, which a namesake elsewhere
/// also declares.
fn side_effect_module(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/reg.ts", "export function reg() { return 1; }\n")
        .file("src/fx.ts", before)
        .file("src/barrel.ts", "export * from './fx';\n")
        .file(
            "src/main.ts",
            "import './fx';\nexport const started = true;\n",
        )
        .file(
            "src/elsewhere.ts",
            "export function fxName() { return 2; }\n",
        )
        .file(
            "src/use.ts",
            "import { fxName } from './barrel';\nexport function use() { return fxName(); }\n",
        )
        .write("src/fx.ts", after)
}

/// The module gains an export: the barrel and the side-effect import keep
/// their edges to its file, and the name through the barrel moves to it.
pub fn typescript_side_effect_module_gains_an_export() -> Case {
    side_effect_module(SIDE_EFFECT_MODULE, SIDE_EFFECT_MODULE_EXPORTING)
        .edge_before("file:src/barrel.ts", "imports", "file:src/fx.ts")
        .edge_before("file:src/main.ts", "imports", "file:src/fx.ts")
        .edge_after("file:src/barrel.ts", "imports", "file:src/fx.ts")
        .edge_after("file:src/main.ts", "imports", "file:src/fx.ts")
        .edge_after("function use", "calls", "function fxName @src/fx.ts")
}

/// And loses it: both edges stay, and the name through the barrel no
/// longer reaches the module.
pub fn typescript_side_effect_module_loses_its_export() -> Case {
    side_effect_module(SIDE_EFFECT_MODULE_EXPORTING, SIDE_EFFECT_MODULE)
        .edge_before("file:src/barrel.ts", "imports", "file:src/fx.ts")
        .edge_before("file:src/main.ts", "imports", "file:src/fx.ts")
        .edge_before("function use", "calls", "function fxName @src/fx.ts")
        .edge_after("file:src/barrel.ts", "imports", "file:src/fx.ts")
        .edge_after("file:src/main.ts", "imports", "file:src/fx.ts")
}

/// A module with no export that a namespace import and a default import
/// name changes from `before` to `after`; another file calls `fxName`
/// through the namespace.
fn namespace_imported_module(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/reg.ts", "export function reg() { return 1; }\n")
        .file("src/fx.ts", before)
        .file(
            "src/main.ts",
            "import * as fx from './fx';\nimport fxDefault from './fx';\nexport function run() { return [fx.fxName(), fxDefault]; }\n",
        )
        .write("src/fx.ts", after)
}

/// The module gains an export: both bindings keep linking its file, and
/// the call through the namespace reaches the new export.
pub fn typescript_namespace_imported_module_gains_an_export() -> Case {
    namespace_imported_module(SIDE_EFFECT_MODULE, SIDE_EFFECT_MODULE_EXPORTING)
        .edge_throughout("file:src/main.ts", "imports", "file:src/fx.ts")
        .edge_after("function run", "calls", "function fxName @src/fx.ts")
}

/// And loses it: both bindings still link its file, and the call through
/// the namespace no longer reaches the module.
pub fn typescript_namespace_imported_module_loses_its_export() -> Case {
    namespace_imported_module(SIDE_EFFECT_MODULE_EXPORTING, SIDE_EFFECT_MODULE)
        .edge_throughout("file:src/main.ts", "imports", "file:src/fx.ts")
        .edge_before("function run", "calls", "function fxName @src/fx.ts")
}

const CLAUSE_DEFAULT_EXPRESSION: &str = "export const getComputedToken = (seed: number) => seed + 1;\n\nfunction useToken(): [number] {\n  return [getComputedToken(1)];\n}\n\nexport default wrap(useToken);\nfunction wrap<T>(x: T): T {\n  return x;\n}\n";
const CLAUSE_DEFAULT_DECLARATION: &str = "export const getComputedToken = (seed: number) => seed + 1;\n\nexport default function useToken(): [number] {\n  return [getComputedToken(1)];\n}\n";

/// A module a barrel default imports and hands on renamed, `export {
/// useToken as useInternalToken }`, changes its `export default` from
/// `before` to `after`; an unchanged file calls the renamed name, which no
/// declaration has, so only the module's statement can answer it.
fn clause_default(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/theme/useToken.ts", before)
        .file(
            "src/theme/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            "src/use.ts",
            "import { useInternalToken } from './theme/internal';\nexport function consume() {\n  useInternalToken();\n}\n",
        )
        .write("src/theme/useToken.ts", after)
}

/// An expression default becomes a declaration of the function it wrapped:
/// the renamed name comes to call it.
pub fn typescript_clause_default_becomes_a_declaration() -> Case {
    clause_default(CLAUSE_DEFAULT_EXPRESSION, CLAUSE_DEFAULT_DECLARATION)
        .no_edge_before("function consume", "calls", "function useToken")
        .edge_after("function consume", "calls", "function useToken")
}

/// And back: the renamed name no longer calls the function, nor the
/// function the module exports above it.
pub fn typescript_clause_default_becomes_an_expression() -> Case {
    clause_default(CLAUSE_DEFAULT_DECLARATION, CLAUSE_DEFAULT_EXPRESSION)
        .edge_before("function consume", "calls", "function useToken")
        .no_edge_after("function consume", "calls", "function useToken")
        .no_edge_after("function consume", "calls", "getComputedToken")
}

const CLAUSE_DEFAULT_EXPRESSION_AFTER_A_COMMENT: &str = "export const getComputedToken = (seed: number) => seed + 1;\n\nfunction useToken(): [number] {\n  return [getComputedToken(1)];\n}\n\n/* the hook */ export default wrap(useToken);\nfunction wrap<T>(x: T): T {\n  return x;\n}\n";
const CLAUSE_DEFAULT_DECLARATION_AFTER_A_COMMENT: &str = "export const getComputedToken = (seed: number) => seed + 1;\n\n/* the hook */ export default function useToken(): [number] {\n  return [getComputedToken(1)];\n}\n";

/// The same with a block comment before `export default` on its line, which
/// the statement reader reads past: the renamed name comes to call the
/// declared function.
pub fn typescript_clause_default_after_a_comment_becomes_a_declaration() -> Case {
    clause_default(
        CLAUSE_DEFAULT_EXPRESSION_AFTER_A_COMMENT,
        CLAUSE_DEFAULT_DECLARATION_AFTER_A_COMMENT,
    )
    .no_edge_before("function consume", "calls", "function useToken")
    .edge_after("function consume", "calls", "function useToken")
}

/// And back.
pub fn typescript_clause_default_after_a_comment_becomes_an_expression() -> Case {
    clause_default(
        CLAUSE_DEFAULT_DECLARATION_AFTER_A_COMMENT,
        CLAUSE_DEFAULT_EXPRESSION_AFTER_A_COMMENT,
    )
    .edge_before("function consume", "calls", "function useToken")
    .no_edge_after("function consume", "calls", "function useToken")
}

// ----- the declaration a module's default names changes kind ----------------

const DEFAULT_DESTRUCTURED: &str =
    "const o = { alpha: 1 };\nconst { alpha } = o;\nexport default alpha;\n";
const DEFAULT_CONSTANT: &str =
    "const o = { alpha: 1 };\nconst alpha = o.alpha;\nexport default alpha;\n";
const DEFAULT_INTERFACE: &str = "interface alpha {\n  x: number;\n}\nexport default alpha;\n";
const DEFAULT_CLASS: &str = "class alpha {\n  x = 1;\n}\nexport default alpha;\n";
const DEFAULT_ENUM: &str = "enum alpha {\n  A,\n}\nexport default alpha;\n";
const DEFAULT_FUNCTION: &str = "function alpha() {\n  return 2;\n}\nexport default alpha;\n";
const DEFAULT_ENUM_BESIDE_AN_EXPORT: &str =
    "export function helper() {\n  return 1;\n}\nenum alpha {\n  A,\n}\nexport default alpha;\n";
const DEFAULT_FUNCTION_BESIDE_AN_EXPORT: &str = "export function helper() {\n  return 1;\n}\nfunction alpha() {\n  return 2;\n}\nexport default alpha;\n";
const DEFAULT_NEXT_LINE_INTERFACE: &str =
    "interface alpha {\n  x: number;\n}\nexport default\n  alpha;\n";
const DEFAULT_NEXT_LINE_CLASS: &str = "class alpha {\n  x = 1;\n}\nexport default\n  alpha;\n";

/// A module whose `export default alpha` a barrel default imports and hands
/// on renamed, `export { mDefault as theDefault }`, keeps that statement
/// while what declares `alpha` changes from `before` to `after`; an
/// unchanged file instantiates the renamed name. The statement reads the
/// same both times, so only the kind of `alpha`'s declaration decides
/// whether the renamed name is it: a function, class, constant or variable
/// can be, an interface, an enum or a destructured binding (no node) cannot.
fn clause_default_names(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/m.ts", before)
        .file(
            "src/barrel.ts",
            "import mDefault from './m';\nexport { mDefault as theDefault };\n",
        )
        .file(
            "src/use.ts",
            "import { theDefault } from './barrel';\nexport function consume() {\n  return new theDefault();\n}\n",
        )
        .write("src/m.ts", after)
}

/// A destructured binding becomes a constant: the renamed name comes to be
/// the constant.
pub fn typescript_clause_default_destructured_binding_becomes_a_constant() -> Case {
    clause_default_names(DEFAULT_DESTRUCTURED, DEFAULT_CONSTANT).edge_after(
        "function consume",
        "instantiates",
        "constant alpha @src/m.ts",
    )
}

/// And back: the renamed name is no declaration of the module again.
pub fn typescript_clause_default_constant_becomes_a_destructured_binding() -> Case {
    clause_default_names(DEFAULT_CONSTANT, DEFAULT_DESTRUCTURED).edge_before(
        "function consume",
        "instantiates",
        "constant alpha @src/m.ts",
    )
}

/// An interface becomes a class of the same name: the renamed name comes to
/// be the class.
pub fn typescript_clause_default_interface_becomes_a_class() -> Case {
    clause_default_names(DEFAULT_INTERFACE, DEFAULT_CLASS).edge_after(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_clause_default_class_becomes_an_interface() -> Case {
    clause_default_names(DEFAULT_CLASS, DEFAULT_INTERFACE).edge_before(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// An enum becomes a function of the same name: the renamed name comes to
/// be the function.
pub fn typescript_clause_default_enum_becomes_a_function() -> Case {
    clause_default_names(DEFAULT_ENUM, DEFAULT_FUNCTION).edge_after(
        "function consume",
        "instantiates",
        "function alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_clause_default_function_becomes_an_enum() -> Case {
    clause_default_names(DEFAULT_FUNCTION, DEFAULT_ENUM).edge_before(
        "function consume",
        "instantiates",
        "function alpha @src/m.ts",
    )
}

/// The same beside a function the module exports: the renamed name comes to
/// be `alpha`, and is never the exported function, which a first-export
/// guess would take.
pub fn typescript_clause_default_enum_becomes_a_function_beside_an_export() -> Case {
    clause_default_names(
        DEFAULT_ENUM_BESIDE_AN_EXPORT,
        DEFAULT_FUNCTION_BESIDE_AN_EXPORT,
    )
    .no_edge_before("function consume", "instantiates", "function helper")
    .edge_after(
        "function consume",
        "instantiates",
        "function alpha @src/m.ts",
    )
    .no_edge_after("function consume", "instantiates", "function helper")
}

/// And back.
pub fn typescript_clause_default_function_becomes_an_enum_beside_an_export() -> Case {
    clause_default_names(
        DEFAULT_FUNCTION_BESIDE_AN_EXPORT,
        DEFAULT_ENUM_BESIDE_AN_EXPORT,
    )
    .edge_before(
        "function consume",
        "instantiates",
        "function alpha @src/m.ts",
    )
    .no_edge_after("function consume", "instantiates", "function helper")
}

/// A statement that writes its name on the next line, `export default\n
/// alpha;`, which only the statement reader reads: an interface becomes a
/// class and the renamed name comes to be the class.
pub fn typescript_clause_default_on_the_next_line_interface_becomes_a_class() -> Case {
    clause_default_names(DEFAULT_NEXT_LINE_INTERFACE, DEFAULT_NEXT_LINE_CLASS).edge_after(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_clause_default_on_the_next_line_class_becomes_an_interface() -> Case {
    clause_default_names(DEFAULT_NEXT_LINE_CLASS, DEFAULT_NEXT_LINE_INTERFACE).edge_before(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

const COMMONJS_DESTRUCTURED: &str =
    "const o = { alpha: 1 };\nconst { alpha } = o;\nmodule.exports = alpha;\n";
const COMMONJS_CONSTANT: &str =
    "const o = { alpha: 1 };\nconst alpha = o.alpha;\nmodule.exports = alpha;\n";

/// The CommonJS form, `module.exports = alpha`, in JavaScript: the binding
/// `alpha` changes from `before` to `after`.
fn clause_commonjs_default_names(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::JavaScript])
        .file("src/m.js", before)
        .file(
            "src/barrel.js",
            "import mDefault from './m';\nexport { mDefault as theDefault };\n",
        )
        .file(
            "src/use.js",
            "import { theDefault } from './barrel';\nexport function consume() {\n  return new theDefault();\n}\n",
        )
        .write("src/m.js", after)
}

/// A destructured binding becomes a constant: the renamed name comes to be
/// the constant.
pub fn javascript_clause_commonjs_default_destructured_binding_becomes_a_constant() -> Case {
    clause_commonjs_default_names(COMMONJS_DESTRUCTURED, COMMONJS_CONSTANT).edge_after(
        "function consume",
        "instantiates",
        "constant alpha @src/m.js",
    )
}

/// And back.
pub fn javascript_clause_commonjs_default_constant_becomes_a_destructured_binding() -> Case {
    clause_commonjs_default_names(COMMONJS_CONSTANT, COMMONJS_DESTRUCTURED).edge_before(
        "function consume",
        "instantiates",
        "constant alpha @src/m.js",
    )
}

const CLAUSE_FORM_INTERFACE: &str =
    "interface alpha {\n  x: number;\n}\nexport { alpha as default };\n";
const CLAUSE_FORM_CLASS: &str = "class alpha {\n  x = 1;\n}\nexport { alpha as default };\n";

/// The same edits under a default import of the module itself, `import
/// theDefault from './m'`, with no barrel between.
fn default_import_names(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/m.ts", before)
        .file(
            "src/use.ts",
            "import theDefault from './m';\nexport function consume() {\n  return new theDefault();\n}\n",
        )
        .write("src/m.ts", after)
}

/// An interface becomes a class: the default import comes to be the class.
pub fn typescript_default_import_interface_becomes_a_class() -> Case {
    default_import_names(DEFAULT_INTERFACE, DEFAULT_CLASS).edge_after(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_default_import_class_becomes_an_interface() -> Case {
    default_import_names(DEFAULT_CLASS, DEFAULT_INTERFACE).edge_before(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// A destructured binding becomes a constant: the default import comes to
/// be the constant.
pub fn typescript_default_import_destructured_binding_becomes_a_constant() -> Case {
    default_import_names(DEFAULT_DESTRUCTURED, DEFAULT_CONSTANT).edge_after(
        "function consume",
        "instantiates",
        "constant alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_default_import_constant_becomes_a_destructured_binding() -> Case {
    default_import_names(DEFAULT_CONSTANT, DEFAULT_DESTRUCTURED).edge_before(
        "function consume",
        "instantiates",
        "constant alpha @src/m.ts",
    )
}

/// The clause form, `export { alpha as default }`: an interface becomes a
/// class and the default import comes to be the class.
pub fn typescript_default_import_of_a_clause_default_interface_becomes_a_class() -> Case {
    default_import_names(CLAUSE_FORM_INTERFACE, CLAUSE_FORM_CLASS).edge_after(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_default_import_of_a_clause_default_class_becomes_an_interface() -> Case {
    default_import_names(CLAUSE_FORM_CLASS, CLAUSE_FORM_INTERFACE).edge_before(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// Through the barrel, the clause form states the default as the statement
/// does: an interface becomes a class and the renamed name comes to be the
/// class.
pub fn typescript_clause_default_of_a_clause_form_interface_becomes_a_class() -> Case {
    clause_default_names(CLAUSE_FORM_INTERFACE, CLAUSE_FORM_CLASS).edge_after(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

/// And back.
pub fn typescript_clause_default_of_a_clause_form_class_becomes_an_interface() -> Case {
    clause_default_names(CLAUSE_FORM_CLASS, CLAUSE_FORM_INTERFACE).edge_before(
        "function consume",
        "instantiates",
        "class alpha @src/m.ts",
    )
}

// ----- a default handed on is only a top-level declaration ------------------

const DEFAULT_ONLY_A_MEMBER: &str =
    "export const api = { useToken: function () { return 0; } };\nexport default useToken;\n";
const DEFAULT_A_MEMBER_AND_A_DECLARATION: &str = "export const api = { useToken: function () { return 0; } };\nfunction useToken() {\n  return 1;\n}\nexport default useToken;\n";
const DEFAULT_IN_A_NAMESPACE: &str =
    "namespace api { export function useToken() { return 0; } }\nexport default useToken;\n";
const DEFAULT_OUT_OF_THE_NAMESPACE: &str = "namespace api { export const x = 1; }\nfunction useToken() {\n  return 0;\n}\nexport default useToken;\n";

/// A module whose `export default useToken` a barrel default imports and
/// hands on renamed changes from `before` to `after`, its statement and so
/// its digest unchanged: what decides whether the renamed name binds is
/// whether the module declares `useToken` at its top level.
fn top_level_default(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/theme/useToken.ts", before)
        .file(
            "src/theme/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            "src/use.ts",
            "import { useInternalToken } from './theme/internal';\nexport function consume() {\n  useInternalToken();\n}\n",
        )
        .write("src/theme/useToken.ts", after)
}

/// A module whose default names only an object's method gains a top-level
/// function of the name: the renamed name comes to call it, never the
/// method.
pub fn typescript_default_beside_a_member_gains_a_top_level_declaration() -> Case {
    top_level_default(DEFAULT_ONLY_A_MEMBER, DEFAULT_A_MEMBER_AND_A_DECLARATION)
        .no_edge_before(
            "function consume",
            "calls",
            "function api::useToken @src/theme/useToken.ts",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function api::useToken @src/theme/useToken.ts",
        )
}

/// And back: the renamed name binds nothing, not the method.
pub fn typescript_default_beside_a_member_loses_its_top_level_declaration() -> Case {
    top_level_default(DEFAULT_A_MEMBER_AND_A_DECLARATION, DEFAULT_ONLY_A_MEMBER)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function api::useToken @src/theme/useToken.ts",
        )
}

/// A default whose only node of its name is a TypeScript namespace member
/// (bare-named, as a top-level declaration is) moves out of the namespace:
/// the renamed name comes to call the top-level function.
pub fn typescript_default_moves_out_of_a_namespace() -> Case {
    top_level_default(DEFAULT_IN_A_NAMESPACE, DEFAULT_OUT_OF_THE_NAMESPACE)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And back into it: the renamed name binds nothing, not the member.
pub fn typescript_default_moves_into_a_namespace() -> Case {
    top_level_default(DEFAULT_OUT_OF_THE_NAMESPACE, DEFAULT_IN_A_NAMESPACE)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
}

// The declaration keeps its line and column whether a block is around it,
// and extraction makes no node for the block: the nodes are the same either
// way, and only the module's text says the default is a block's member.
const DEFAULT_OUTSIDE_A_BLOCK: &str =
    "// api\nexport function useToken() { return 0; }\n//\nexport default useToken;\n";
const DEFAULT_INSIDE_A_BLOCK: &str =
    "namespace api {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_INSIDE_A_DOTTED_BLOCK: &str = "namespace api.inner {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_INSIDE_A_MODULE_BLOCK: &str = "declare module 'api' {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n";

/// A namespace block comes around the default's declaration, which keeps
/// its node: the renamed name comes to bind nothing.
pub fn typescript_default_gains_a_namespace_block_around_it() -> Case {
    top_level_default(DEFAULT_OUTSIDE_A_BLOCK, DEFAULT_INSIDE_A_BLOCK)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And the block goes: the renamed name comes to call the declaration.
pub fn typescript_default_loses_the_namespace_block_around_it() -> Case {
    top_level_default(DEFAULT_INSIDE_A_BLOCK, DEFAULT_OUTSIDE_A_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// A `declare module` block comes around the declaration: the same.
pub fn typescript_default_gains_a_module_block_around_it() -> Case {
    top_level_default(DEFAULT_OUTSIDE_A_BLOCK, DEFAULT_INSIDE_A_MODULE_BLOCK)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And it goes.
pub fn typescript_default_loses_the_module_block_around_it() -> Case {
    top_level_default(DEFAULT_INSIDE_A_MODULE_BLOCK, DEFAULT_OUTSIDE_A_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// The namespace around the default is renamed to a dotted name: still a
/// block's member, the renamed name binds nothing before and after.
pub fn typescript_namespace_around_a_default_gets_a_dotted_name() -> Case {
    top_level_default(DEFAULT_INSIDE_A_BLOCK, DEFAULT_INSIDE_A_DOTTED_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And back to a plain name.
pub fn typescript_namespace_around_a_default_loses_its_dotted_name() -> Case {
    top_level_default(DEFAULT_INSIDE_A_DOTTED_BLOCK, DEFAULT_INSIDE_A_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

const STAR_NO_DEFAULT: &str = "export function f() {\n  return 0;\n}\nexport * from './other';\n";
const STAR_CLAUSE_DEFAULT: &str = "export function f() {\n  return 0;\n}\nfunction hidden() {\n  return 1;\n}\nexport { hidden as default };\nexport * from './other';\n";

/// A module beside an `export *` of a module with a default of its own,
/// default imported by a barrel and handed on renamed, changes from
/// `before` to `after`.
fn star_default(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript])
        .file("src/m.ts", before)
        .file(
            "src/other.ts",
            "function other() {\n  return 3;\n}\nexport default other;\n",
        )
        .file(
            "src/barrel.ts",
            "import d from './m';\nexport { d as given };\n",
        )
        .file(
            "src/use.ts",
            "import { given } from './barrel';\nexport function consume() {\n  return given();\n}\n",
        )
        .write("src/m.ts", after)
}

/// The module gains a clause default: the renamed name comes to call it.
/// Before, an `export *` forwards no default, so the name binds nothing.
pub fn typescript_module_beside_an_export_star_gains_a_clause_default() -> Case {
    star_default(STAR_NO_DEFAULT, STAR_CLAUSE_DEFAULT)
        .no_edge_before("function consume", "calls", "function other @src/other.ts")
        .edge_after("function consume", "calls", "function hidden @src/m.ts")
        .no_edge_after("function consume", "calls", "function other @src/other.ts")
}

/// And back: the name binds nothing, not the forwarded module's default.
pub fn typescript_module_beside_an_export_star_loses_its_clause_default() -> Case {
    star_default(STAR_CLAUSE_DEFAULT, STAR_NO_DEFAULT)
        .edge_before("function consume", "calls", "function hidden @src/m.ts")
        .no_edge_after("function consume", "calls", "function other @src/other.ts")
}

// ----- a component's re-exports are read by its path ------------------------

const VUE_ALIAS: &str = "<script lang=\"ts\">\nfunction helper() { return 1; }\nexport { helper as util };\n</script>\n";
const VUE_ALIAS_IMPORTER: &str = "<script lang=\"ts\">\nimport { util } from './Tok.vue';\nexport function g() { return util(); }\n</script>\n";
const TS_ALIAS_IMPORTER: &str =
    "import { util } from './Tok.vue';\nexport function f() {\n  return util();\n}\n";

/// A Vue component's `export { helper as util }`, imported by a TypeScript
/// file and by another component: an edit of the TypeScript importer, and
/// both bind `util` before and after, a sync as a fresh index.
pub fn vue_alias_read_by_a_typescript_and_a_vue_importer_meets_an_edit() -> Case {
    Case::new(Change::BodyEdit, &[Language::TypeScript, Language::Vue])
        .file("src/Tok.vue", VUE_ALIAS)
        .file("src/a.ts", TS_ALIAS_IMPORTER)
        .file("src/B.vue", VUE_ALIAS_IMPORTER)
        .write(
            "src/a.ts",
            "import { util } from './Tok.vue';\nexport function f() {\n  return util();\n}\nexport function extra() {\n  return 0;\n}\n",
        )
        .edge_before("function f", "calls", "function helper @src/Tok.vue:2")
        .edge_before("function g", "calls", "function helper @src/Tok.vue:2")
        .edge_after("function f", "calls", "function helper @src/Tok.vue:2")
        .edge_after("function g", "calls", "function helper @src/Tok.vue:2")
}

/// The same alias read by a component importer alone, which an edit gives a
/// second call: the component binds `util` as a TypeScript file does.
pub fn vue_alias_read_by_a_vue_importer_alone_meets_an_edit() -> Case {
    Case::new(Change::BodyEdit, &[Language::Vue])
        .file("src/Tok.vue", VUE_ALIAS)
        .file("src/B.vue", VUE_ALIAS_IMPORTER)
        .write(
            "src/B.vue",
            "<script lang=\"ts\">\nimport { util } from './Tok.vue';\nexport function g() { return util(); }\nexport function h() { return util(); }\n</script>\n",
        )
        .edge_after("function g", "calls", "function helper @src/Tok.vue:2")
        .edge_after("function h", "calls", "function helper @src/Tok.vue:2")
}

// ----- a default handed on is only a binding at module scope ---------------

// `useToken` declared at the module's top level, in an immediately invoked
// function, in a function's body, in an `if` block, and as a function
// expression's own name. The block's brace stands where the top-level
// text has a comment, so the declaration keeps its node either way.
const DEFAULT_AT_THE_TOP: &str =
    "// ready\nfunction useToken() { return 0; }\n//\nexport default useToken;\n";
const DEFAULT_IN_AN_IIFE: &str =
    "(function () {\nfunction useToken() { return 0; }\n})();\nexport default useToken;\n";
const DEFAULT_IN_A_FUNCTION_BODY: &str = "export function outer() {\nfunction useToken() { return 0; }\nreturn useToken();\n}\nexport default useToken;\n";
const DEFAULT_IN_AN_IF_BLOCK: &str =
    "if (ready) {\nfunction useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_A_FUNCTION_EXPRESSION_NAME: &str =
    "export const x =\nfunction useToken() { return 0; };\nexport default useToken;\n";

/// The node of `text`'s declaration of `useToken`: a function's body
/// qualifies it by the function.
fn declaration_of(text: &str) -> &'static str {
    if text == DEFAULT_IN_A_FUNCTION_BODY {
        "function outer::useToken @src/theme/useToken.ts"
    } else {
        "function useToken @src/theme/useToken.ts"
    }
}

/// The renamed name a barrel hands on calls `useToken` at line 2 when the
/// module declares it at its top level, and nothing otherwise, before and
/// after the module changes from `before` to `after`.
fn moved_default(before: &'static str, after: &'static str) -> Case {
    let case = top_level_default(before, after);
    let case = if before == DEFAULT_AT_THE_TOP {
        case.edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
    } else {
        case.no_edge_before("function consume", "calls", declaration_of(before))
    };
    if after == DEFAULT_AT_THE_TOP {
        case.edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
    } else {
        case.no_edge_after("function consume", "calls", declaration_of(after))
    }
}

/// The function moves out of an immediately invoked function to the top.
pub fn typescript_default_moves_out_of_an_iife() -> Case {
    moved_default(DEFAULT_IN_AN_IIFE, DEFAULT_AT_THE_TOP)
}

/// And back into it.
pub fn typescript_default_moves_into_an_iife() -> Case {
    moved_default(DEFAULT_AT_THE_TOP, DEFAULT_IN_AN_IIFE)
}

/// The `if` block around it goes; its node is the same.
pub fn typescript_default_loses_the_if_block_around_it() -> Case {
    moved_default(DEFAULT_IN_AN_IF_BLOCK, DEFAULT_AT_THE_TOP)
}

/// And comes back.
pub fn typescript_default_gains_an_if_block_around_it() -> Case {
    moved_default(DEFAULT_AT_THE_TOP, DEFAULT_IN_AN_IF_BLOCK)
}

/// A function expression's name becomes a declaration of the module.
pub fn typescript_default_function_expression_becomes_a_declaration() -> Case {
    moved_default(DEFAULT_A_FUNCTION_EXPRESSION_NAME, DEFAULT_AT_THE_TOP)
}

/// And back.
pub fn typescript_default_declaration_becomes_a_function_expression() -> Case {
    moved_default(DEFAULT_AT_THE_TOP, DEFAULT_A_FUNCTION_EXPRESSION_NAME)
}

/// From a function's body into an `if` block, and on into an immediately
/// invoked function, and back: never a binding of the module.
pub fn typescript_default_moves_from_a_function_body_into_a_block() -> Case {
    moved_default(DEFAULT_IN_A_FUNCTION_BODY, DEFAULT_IN_AN_IF_BLOCK)
}

/// And back.
pub fn typescript_default_moves_from_a_block_into_a_function_body() -> Case {
    moved_default(DEFAULT_IN_AN_IF_BLOCK, DEFAULT_IN_A_FUNCTION_BODY)
}

/// From an `if` block into an immediately invoked function.
pub fn typescript_default_moves_from_a_block_into_an_iife() -> Case {
    moved_default(DEFAULT_IN_AN_IF_BLOCK, DEFAULT_IN_AN_IIFE)
}

/// And back.
pub fn typescript_default_moves_from_an_iife_into_a_block() -> Case {
    moved_default(DEFAULT_IN_AN_IIFE, DEFAULT_IN_AN_IF_BLOCK)
}

/// From an immediately invoked function into a function's body.
pub fn typescript_default_moves_from_an_iife_into_a_function_body() -> Case {
    moved_default(DEFAULT_IN_AN_IIFE, DEFAULT_IN_A_FUNCTION_BODY)
}

/// And back.
pub fn typescript_default_moves_from_a_function_body_into_an_iife() -> Case {
    moved_default(DEFAULT_IN_A_FUNCTION_BODY, DEFAULT_IN_AN_IIFE)
}

// A bodiless declaration of the name, which extraction makes no node for,
// becomes the module's top-level function, a nested function of the name in
// place: the text's declarations read the same, top-level then nested, and
// a nested node is there before and after; only the top-level node is new.
const DEFAULT_DECLARED_BESIDE_AN_IIFE: &str = "declare function useToken(): number;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
const DEFAULT_DEFINED_BESIDE_AN_IIFE: &str = "function useToken(): number { return 1; }\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";

/// The declaration gains a body: the renamed name comes to call it.
pub fn typescript_default_declaration_beside_an_iife_gains_a_body() -> Case {
    top_level_default(
        DEFAULT_DECLARED_BESIDE_AN_IIFE,
        DEFAULT_DEFINED_BESIDE_AN_IIFE,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:1",
    )
}

/// And loses it: the renamed name binds nothing, not the nested function.
pub fn typescript_default_declaration_beside_an_iife_loses_its_body() -> Case {
    top_level_default(
        DEFAULT_DEFINED_BESIDE_AN_IIFE,
        DEFAULT_DECLARED_BESIDE_AN_IIFE,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:1",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
}

const CJS_EXPORTS_IN_THE_IIFE: &str =
    "(function () {\n  function useToken() { return 0; }\n  module.exports = useToken;\n})();\n";
const CJS_EXPORTS_OUT_OF_THE_IIFE: &str =
    "(function () {\n  function useToken() { return 0; }\n})();\nmodule.exports = useToken;\n";

/// A CommonJS module whose `module.exports = useToken` a barrel default
/// imports and hands on renamed changes from `before` to `after`.
fn commonjs_default(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::JavaScript])
        .file("src/m.js", before)
        .file(
            "src/barrel.js",
            "import useToken from './m';\nexport { useToken as useCjsToken };\n",
        )
        .file(
            "src/use.js",
            "import { useCjsToken } from './barrel';\nexport function consume() {\n  return useCjsToken();\n}\n",
        )
        .write("src/m.js", after)
}

/// `module.exports` moves out of the immediately invoked function that
/// declares the function: the renamed name comes to bind nothing.
pub fn javascript_module_exports_moves_out_of_the_iife() -> Case {
    commonjs_default(CJS_EXPORTS_IN_THE_IIFE, CJS_EXPORTS_OUT_OF_THE_IIFE)
        .edge_before("function consume", "calls", "function useToken @src/m.js:2")
        .no_edge_after("function consume", "calls", "function useToken @src/m.js:2")
}

/// And back in (UMD): it calls the function again.
pub fn javascript_module_exports_moves_into_the_iife() -> Case {
    commonjs_default(CJS_EXPORTS_OUT_OF_THE_IIFE, CJS_EXPORTS_IN_THE_IIFE)
        .no_edge_before("function consume", "calls", "function useToken @src/m.js:2")
        .edge_after("function consume", "calls", "function useToken @src/m.js:2")
}

const DEFAULT_INSIDE_A_CJK_BLOCK: &str =
    "namespace 工具 {\nexport function useToken() { return 0; }\n}\nexport default useToken;\n";

/// The namespace around the default is renamed to a name beyond ASCII
/// words: still a namespace's member, the renamed name binds nothing.
pub fn typescript_namespace_around_a_default_gets_a_non_ascii_name() -> Case {
    top_level_default(DEFAULT_INSIDE_A_BLOCK, DEFAULT_INSIDE_A_CJK_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And back to an ASCII name.
pub fn typescript_namespace_around_a_default_loses_its_non_ascii_name() -> Case {
    top_level_default(DEFAULT_INSIDE_A_CJK_BLOCK, DEFAULT_INSIDE_A_BLOCK)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

// A bodiless declaration of the name and a block's function of it trade
// places: the function keeps its line, column and node, the block now holds
// the signature, and the declarations read the same, binding then not.
const DEFAULT_DECLARED_BEFORE_A_BLOCK: &str = "declare function useToken(): number;\n{\nfunction useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_DEFINED_BEFORE_A_BLOCK: &str = "// x\n\nfunction useToken() { return 0; }\n{ declare function useToken(): number; }\nexport default useToken;\n";

/// The block's function comes out of the block as the signature goes into
/// it: the renamed name comes to call the function.
pub fn typescript_default_trades_places_with_a_signature() -> Case {
    top_level_default(
        DEFAULT_DECLARED_BEFORE_A_BLOCK,
        DEFAULT_DEFINED_BEFORE_A_BLOCK,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
}

// A destructured binding of the name, which extraction makes no node for,
// becomes a constant of it, a nested function of the name there both times:
// only the constant's node is new, and the module's reading of its
// declarations tells a destructured binding from a constant.
const DEFAULT_DESTRUCTURED_BESIDE_AN_IIFE: &str = "const api = makeHooks();\nexport const { useToken } = api;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";
const DEFAULT_A_CONSTANT_BESIDE_AN_IIFE: &str = "const api = makeHooks();\nexport const useToken = api.useToken;\n(function () {\n  function useToken() { return 0; }\n})();\nexport default useToken;\n";

/// The renamed name comes to bind the constant, never the nested function.
pub fn typescript_default_destructured_binding_becomes_a_constant() -> Case {
    top_level_default(
        DEFAULT_DESTRUCTURED_BESIDE_AN_IIFE,
        DEFAULT_A_CONSTANT_BESIDE_AN_IIFE,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:4",
    )
    .edge_after(
        "function consume",
        "calls",
        "constant useToken @src/theme/useToken.ts:2",
    )
}

// A destructured binding of the name, which extraction makes no node for,
// and a block's function of it trade places, the function keeping its line,
// column and node: the declarations read the same in order, binding then
// not, as with a signature.
const DEFAULT_DESTRUCTURED_BEFORE_A_BLOCK: &str = "const { useToken } = api;\n{\nfunction useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_DEFINED_BEFORE_A_DESTRUCTURING: &str = "// x\n\nfunction useToken() { return 0; }\n{ const { useToken } = api; }\nexport default useToken;\n";

/// The renamed name comes to call the function.
pub fn typescript_default_trades_places_with_a_destructured_binding() -> Case {
    top_level_default(
        DEFAULT_DESTRUCTURED_BEFORE_A_BLOCK,
        DEFAULT_DEFINED_BEFORE_A_DESTRUCTURING,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:3",
    )
}

// ----- a declaration whose braces the reader misreads --------------------

// A function of the name in a component whose JSX text has an apostrophe
// before a brace on its line (which hides the braces after it from the
// declaration reader) comes out of the component at the same line and
// column: extraction's name for it changes (`App::useToken`, then
// `useToken`) and its node id holds. Both times a `}` the reader reads
// closes no block, so it trusts no reading of the file and the default is
// nothing.
const DEFAULT_IN_A_MISREAD_COMPONENT: &str = "export function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>;\n  function useToken() { return 0; }\n}\nexport default useToken;\n";
const DEFAULT_AFTER_A_MISREAD_COMPONENT: &str = "export function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>; }\n  function useToken() { return 0; }\n\nexport default useToken;\n";

/// [`top_level_default`] with the module at `src/theme/useToken.tsx`.
fn top_level_default_tsx(before: &'static str, after: &'static str) -> Case {
    Case::new(Change::ReexportEdit, &[Language::TypeScript, Language::Tsx])
        .file("src/theme/useToken.tsx", before)
        .file(
            "src/theme/internal.ts",
            "import useToken from './useToken';\nexport { useToken as useInternalToken };\n",
        )
        .file(
            "src/use.ts",
            "import { useInternalToken } from './theme/internal';\nexport function consume() {\n  useInternalToken();\n}\n",
        )
        .write("src/theme/useToken.tsx", after)
}

/// The function comes out of the component: the renamed name calls nothing
/// before and after.
pub fn typescript_default_comes_out_of_a_misread_component() -> Case {
    top_level_default_tsx(
        DEFAULT_IN_A_MISREAD_COMPONENT,
        DEFAULT_AFTER_A_MISREAD_COMPONENT,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function App::useToken @src/theme/useToken.tsx",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:5",
    )
}

/// And goes back into it.
pub fn typescript_default_goes_into_a_misread_component() -> Case {
    top_level_default_tsx(
        DEFAULT_AFTER_A_MISREAD_COMPONENT,
        DEFAULT_IN_A_MISREAD_COMPONENT,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:5",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function App::useToken @src/theme/useToken.tsx",
    )
}

// A `var` of the name in an anonymous function whose return type is an
// object type, which extraction names as a top-level declaration, moves out
// of the function to the module's top level.
const DEFAULT_IN_AN_OBJECT_RETURNING_CALLBACK: &str = "wrap(function (): { a: number } {\nvar useToken = () => 0;\nreturn { a: 1 };\n});\nexport default useToken;\n";
const DEFAULT_AFTER_AN_OBJECT_RETURNING_CALLBACK: &str = "wrap(function (): { a: number } {\nreturn { a: 1 };\n});\nvar useToken = () => 0;\nexport default useToken;\n";

/// The renamed name comes to call it.
pub fn typescript_default_moves_out_of_an_object_returning_callback() -> Case {
    top_level_default(
        DEFAULT_IN_AN_OBJECT_RETURNING_CALLBACK,
        DEFAULT_AFTER_AN_OBJECT_RETURNING_CALLBACK,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:4",
    )
}

/// And back into it: the renamed name calls nothing.
pub fn typescript_default_moves_into_an_object_returning_callback() -> Case {
    top_level_default(
        DEFAULT_AFTER_AN_OBJECT_RETURNING_CALLBACK,
        DEFAULT_IN_AN_OBJECT_RETURNING_CALLBACK,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:4",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
}

// A class of the name gains a decorator on its line, or on the line above it
// in place of a comment: extraction starts its node at the decorator, which
// the module's reading of its declarations counts among the places the
// class's node can start at.
const DEFAULT_A_CLASS: &str = "class useToken { run() { return 0; } }\nexport default useToken;\n";
const DEFAULT_A_DECORATED_CLASS: &str =
    "@dec class useToken { run() { return 0; } }\nexport default useToken;\n";
const DEFAULT_A_CLASS_UNDER_A_COMMENT: &str =
    "// note\nclass useToken { run() { return 0; } }\nexport default useToken;\n";
const DEFAULT_A_CLASS_UNDER_A_DECORATOR: &str =
    "@dec\nclass useToken { run() { return 0; } }\nexport default useToken;\n";

/// The renamed name instantiates the class before and after.
pub fn typescript_default_class_gains_a_decorator() -> Case {
    top_level_default(DEFAULT_A_CLASS, DEFAULT_A_DECORATED_CLASS)
        .edge_before(
            "function consume",
            "instantiates",
            "class useToken @src/theme/useToken.ts:1",
        )
        .edge_after(
            "function consume",
            "instantiates",
            "class useToken @src/theme/useToken.ts:1",
        )
}

/// And loses it, the class keeping its line and node.
pub fn typescript_default_class_loses_its_decorator() -> Case {
    top_level_default(DEFAULT_A_DECORATED_CLASS, DEFAULT_A_CLASS)
        .edge_before(
            "function consume",
            "instantiates",
            "class useToken @src/theme/useToken.ts:1",
        )
        .edge_after(
            "function consume",
            "instantiates",
            "class useToken @src/theme/useToken.ts:1",
        )
}

/// The comment above the class becomes a decorator: its node now starts on
/// the decorator's line.
pub fn typescript_default_class_gains_a_decorator_line() -> Case {
    top_level_default(
        DEFAULT_A_CLASS_UNDER_A_COMMENT,
        DEFAULT_A_CLASS_UNDER_A_DECORATOR,
    )
    .edge_before(
        "function consume",
        "instantiates",
        "class useToken @src/theme/useToken.ts:2",
    )
    .edge_after(
        "function consume",
        "instantiates",
        "class useToken @src/theme/useToken.ts:1",
    )
}

/// And back to a comment.
pub fn typescript_default_class_loses_its_decorator_line() -> Case {
    top_level_default(
        DEFAULT_A_CLASS_UNDER_A_DECORATOR,
        DEFAULT_A_CLASS_UNDER_A_COMMENT,
    )
    .edge_before(
        "function consume",
        "instantiates",
        "class useToken @src/theme/useToken.ts:1",
    )
    .edge_after(
        "function consume",
        "instantiates",
        "class useToken @src/theme/useToken.ts:2",
    )
}

// A module written without semicolons declares the name on the line after a
// type alias whose type ends with type arguments, and the alias gains or
// loses its semicolon: a statement ends there either way.
const DEFAULT_AFTER_TYPE_ARGUMENTS_AND_A_SEMICOLON: &str =
    "type P = Array<string>;\nfunction useToken() { return 0 }\nexport default useToken;\n";
const DEFAULT_AFTER_TYPE_ARGUMENTS: &str =
    "type P = Array<string>\nfunction useToken() { return 0 }\nexport default useToken;\n";

/// The renamed name calls the function before and after.
pub fn typescript_default_after_type_arguments_loses_a_semicolon() -> Case {
    top_level_default(
        DEFAULT_AFTER_TYPE_ARGUMENTS_AND_A_SEMICOLON,
        DEFAULT_AFTER_TYPE_ARGUMENTS,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
}

/// And gains it back.
pub fn typescript_default_after_type_arguments_gains_a_semicolon() -> Case {
    top_level_default(
        DEFAULT_AFTER_TYPE_ARGUMENTS,
        DEFAULT_AFTER_TYPE_ARGUMENTS_AND_A_SEMICOLON,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
}

// A function of the name follows a line that ends in type arguments, and the
// line becomes an anonymous arrow's head ending in `=>` after the same type
// arguments: the function, at the same line and column and named bare both
// times, becomes the arrow's body, an expression.
const DEFAULT_AFTER_A_TYPE_ARGUMENT_LINE: &str =
    "type P = Box<number>\nfunction useToken() { return 0 }\nexport default useToken;\n";
const DEFAULT_AN_ARROWS_BODY: &str =
    "register((): Box<number> =>\nfunction useToken() { return 0 }\n);\nexport default useToken;\n";

/// The renamed name stops calling it.
pub fn typescript_default_after_type_arguments_becomes_an_arrows_body() -> Case {
    top_level_default(DEFAULT_AFTER_A_TYPE_ARGUMENT_LINE, DEFAULT_AN_ARROWS_BODY)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

/// And comes to call it again.
pub fn typescript_default_an_arrows_body_becomes_a_declaration() -> Case {
    top_level_default(DEFAULT_AN_ARROWS_BODY, DEFAULT_AFTER_A_TYPE_ARGUMENT_LINE)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:2",
        )
}

// A `var` of the name in an anonymous function whose return type is a
// function type with an object type for its result moves out of the
// function to the module's top level.
const DEFAULT_IN_A_FUNCTION_TYPE_RETURNING_CALLBACK: &str = "wrap(function (): () => { a: number } {\nvar useToken = () => 0;\nreturn () => ({ a: 1 });\n});\nexport default useToken;\n";
const DEFAULT_AFTER_A_FUNCTION_TYPE_RETURNING_CALLBACK: &str = "wrap(function (): () => { a: number } {\nreturn () => ({ a: 1 });\n});\nvar useToken = () => 0;\nexport default useToken;\n";

/// The renamed name comes to call it.
pub fn typescript_default_moves_out_of_a_function_type_returning_callback() -> Case {
    top_level_default(
        DEFAULT_IN_A_FUNCTION_TYPE_RETURNING_CALLBACK,
        DEFAULT_AFTER_A_FUNCTION_TYPE_RETURNING_CALLBACK,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:4",
    )
}

/// And back into it: the renamed name calls nothing.
pub fn typescript_default_moves_into_a_function_type_returning_callback() -> Case {
    top_level_default(
        DEFAULT_AFTER_A_FUNCTION_TYPE_RETURNING_CALLBACK,
        DEFAULT_IN_A_FUNCTION_TYPE_RETURNING_CALLBACK,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:4",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.ts:2",
    )
}

// A function of the name in a function whose JSX text hides one `{` (an
// apostrophe before an arrow's `{` on its line) and the function's own `}`
// (an apostrophe before it on its line): the braces the reader reads
// balance, and it reads the function at module scope. The function around
// it is named (`App::useToken`) or anonymous (`useToken`, the reading
// KNOWN_DIFFS records), at the same line and column, its node id held and
// the text the digest reads the same: only extraction's name for it tells
// them apart.
const DEFAULT_IN_A_NAMED_BALANCED_MISREAD: &str = "function App(props: any) {\n  const el = <p>Don't go <b onClick={() =>\n    props.go()}>here</b></p>;\n  function useToken() { return 0; }\n  return <i>won't</i>; }\nexport default useToken;\n";
const DEFAULT_IN_AN_ANONYMOUS_BALANCED_MISREAD: &str = "wrap(function (props: any) {\n  const el = <p>Don't go <b onClick={() =>\n    props.go()}>here</b></p>;\n  function useToken() { return 0; }\n  return <i>won't</i>; });\nexport default useToken;\n";

/// The function around it loses its name: the synced index reads it as a
/// fresh one does.
pub fn typescript_default_leaves_a_named_balanced_misread() -> Case {
    top_level_default_tsx(
        DEFAULT_IN_A_NAMED_BALANCED_MISREAD,
        DEFAULT_IN_AN_ANONYMOUS_BALANCED_MISREAD,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function App::useToken @src/theme/useToken.tsx",
    )
}

/// And gains it back: the renamed name calls nothing.
pub fn typescript_default_enters_a_named_balanced_misread() -> Case {
    top_level_default_tsx(
        DEFAULT_IN_AN_ANONYMOUS_BALANCED_MISREAD,
        DEFAULT_IN_A_NAMED_BALANCED_MISREAD,
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function App::useToken @src/theme/useToken.tsx",
    )
}

// A top-level function of the name before a component whose JSX text has
// an apostrophe before a brace on its line, or the same words without one:
// with the apostrophe a `}` the reader reads closes no block, and the
// default is nothing.
const DEFAULT_BEFORE_A_COMPONENT: &str = "function useToken() { return 0; }\nexport const A = () => <p>Do not go <a onClick={() => {\n}}>x</a></p>;\nexport default useToken;\n";
const DEFAULT_BEFORE_A_MISREAD_COMPONENT: &str = "function useToken() { return 0; }\nexport const A = () => <p>Don't go <a onClick={() => {\n}}>x</a></p>;\nexport default useToken;\n";

/// The component's text gains the apostrophe: the renamed name stops
/// calling the function.
pub fn typescript_default_beside_a_component_gains_an_apostrophe() -> Case {
    top_level_default_tsx(
        DEFAULT_BEFORE_A_COMPONENT,
        DEFAULT_BEFORE_A_MISREAD_COMPONENT,
    )
    .edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:1",
    )
    .no_edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:1",
    )
}

/// And loses it: the renamed name calls the function again.
pub fn typescript_default_beside_a_component_loses_its_apostrophe() -> Case {
    top_level_default_tsx(
        DEFAULT_BEFORE_A_MISREAD_COMPONENT,
        DEFAULT_BEFORE_A_COMPONENT,
    )
    .no_edge_before(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:1",
    )
    .edge_after(
        "function consume",
        "calls",
        "function useToken @src/theme/useToken.tsx:1",
    )
}

// A `var` of the name at the top is declared again on the next line, in
// place of a comment: two declarations bind the name, and no place in the
// file decides the default between them.
const DEFAULT_ONE_VAR: &str = "var useToken = () => 0;\n// x\nexport default useToken;\n";
const DEFAULT_TWO_VARS: &str =
    "var useToken = () => 0;\nvar useToken = () => 1;\nexport default useToken;\n";

/// The renamed name stops calling the first.
pub fn typescript_default_gains_a_second_declaration() -> Case {
    top_level_default(DEFAULT_ONE_VAR, DEFAULT_TWO_VARS)
        .edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
        .no_edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
}

/// And calls it again once the second goes.
pub fn typescript_default_loses_its_second_declaration() -> Case {
    top_level_default(DEFAULT_TWO_VARS, DEFAULT_ONE_VAR)
        .no_edge_before(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
        .edge_after(
            "function consume",
            "calls",
            "function useToken @src/theme/useToken.ts:1",
        )
}
