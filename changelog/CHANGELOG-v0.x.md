# Changelog

## [0.59.0](https://github.com/sunerpy/codegraph-rust/compare/v0.58.0...v0.59.0) (2026-12-25)


### ⚠ BREAKING CHANGES

* **mcp:** a server started with --path (stdio, through the shared daemon, or serve --http --path) answers an explicit projectPath only when it names the project that session answers for: the index root --path resolves to, the one indexed sub-project the --path folder holds, or the indexed workspace root the session adopted from its client, which may lie outside the --path folder; while the --path folder has no index yet and holds no indexed sub-project, that folder itself. A call naming another project, including a nested project with its own index, gets an isError result. A --path folder that holds several indexed projects answers a projectPath for none of them. Start a server without --path to reach several projects.

### Features

* **cli:** ship the browser viewer without CODEGRAPH_UI ([#473](https://github.com/sunerpy/codegraph-rust/issues/473)) ([e942c6a](https://github.com/sunerpy/codegraph-rust/commit/e942c6ab5824e54a513a18370ac108c19b98dd7f))
* **mcp:** name node ids for same-named symbols and link answers to the viewer ([#478](https://github.com/sunerpy/codegraph-rust/issues/478)) ([c522465](https://github.com/sunerpy/codegraph-rust/commit/c52246590f29ed9cd192e4377e6e1a7fd4a1a32f))
* **ui:** serve the viewer to other machines behind a token ([#470](https://github.com/sunerpy/codegraph-rust/issues/470)) ([cc69cc3](https://github.com/sunerpy/codegraph-rust/commit/cc69cc39fcb99a9e73cb87500e4695cd0e266a4b))


### Bug Fixes

* **cli:** write the zuno target to the config.toml zuno reads ([#474](https://github.com/sunerpy/codegraph-rust/issues/474)) ([2aceb68](https://github.com/sunerpy/codegraph-rust/commit/2aceb68a0f6893a67002ed97c7cc0bd4fb57941d))
* **mcp:** keep every tool answer under 45,000 bytes, notices included ([#476](https://github.com/sunerpy/codegraph-rust/issues/476)) ([29936e6](https://github.com/sunerpy/codegraph-rust/commit/29936e66695b4c697e15f28ad00457f6b8fc2413))
* **mcp:** refuse a projectPath that names another project on a --path server ([#475](https://github.com/sunerpy/codegraph-rust/issues/475)) ([411624e](https://github.com/sunerpy/codegraph-rust/commit/411624e227ee7bdaa831a8736a35b9c1b2620070))
* **watch:** fall back to a full scan when git reports another work-tree path ([#477](https://github.com/sunerpy/codegraph-rust/issues/477)) ([9ce1181](https://github.com/sunerpy/codegraph-rust/commit/9ce11816687fa6b136d6ad38ddaa26b37f0be7b0))
* **watch:** keep git from running programs a repository configures ([#471](https://github.com/sunerpy/codegraph-rust/issues/471)) ([055d757](https://github.com/sunerpy/codegraph-rust/commit/055d7573ef8983ca33632691beb318a5b8b8f6bf))

## [0.58.0](https://github.com/sunerpy/codegraph-rust/compare/v0.57.1...v0.58.0) (2026-12-19)


### Features

* **cli:** affected stops at a process boundary unless --cross-tier is given ([#448](https://github.com/sunerpy/codegraph-rust/issues/448)) ([c3599f5](https://github.com/sunerpy/codegraph-rust/commit/c3599f5cc9cafca612bb7d9f6e5c323465a9e948))
* **cli:** codegraph cycles lists the files that import each other in a circle ([#450](https://github.com/sunerpy/codegraph-rust/issues/450)) ([59433df](https://github.com/sunerpy/codegraph-rust/commit/59433df25553dfd58d4c34314aebb108da2d75ee))
* **cli:** codegraph implementations lists the types that implement or extend a type ([#449](https://github.com/sunerpy/codegraph-rust/issues/449)) ([dfecedb](https://github.com/sunerpy/codegraph-rust/commit/dfecedb47d104c7450bf862ab823d7ec6aedc1ab))
* **cli:** files groups by package with --format package and marks test files in --json ([#447](https://github.com/sunerpy/codegraph-rust/issues/447)) ([8c99f99](https://github.com/sunerpy/codegraph-rust/commit/8c99f9931edc6f50358e0e8c86bb295baae2d590))
* **cli:** init --local-only keeps an existing index folder out of git, and serve accepts --no-telemetry ([#451](https://github.com/sunerpy/codegraph-rust/issues/451)) ([01812fd](https://github.com/sunerpy/codegraph-rust/commit/01812fd595c7d19d6a8dcba299870d5fa71b226a))
* **cli:** status --strict, per-language symbol coverage, and the index's build and unreadable files ([#446](https://github.com/sunerpy/codegraph-rust/issues/446)) ([01bbea4](https://github.com/sunerpy/codegraph-rust/commit/01bbea4bd87c0bb844df8593f474dff0c8ffccb8))
* **explore:** answer a one-symbol question with its definition and every use ([#452](https://github.com/sunerpy/codegraph-rust/issues/452)) ([649bf80](https://github.com/sunerpy/codegraph-rust/commit/649bf804aa2ccc0d260f6cc7d898384c7bf0c082))
* **mcp:** give hosts the server's title and icon ([#434](https://github.com/sunerpy/codegraph-rust/issues/434)) ([86088bf](https://github.com/sunerpy/codegraph-rust/commit/86088bfbf0c575ed6f28b547bffee0eb8bac1952))


### Bug Fixes

* **daemon:** start detached processes on Windows without the session's standard handles ([#461](https://github.com/sunerpy/codegraph-rust/issues/461)) ([fe04682](https://github.com/sunerpy/codegraph-rust/commit/fe046824784d7220b2d20fe55b4f6eb45a673ab3))
* **explore:** count the tests and examples the engine knows, Rust #[cfg(test)] callers included ([#436](https://github.com/sunerpy/codegraph-rust/issues/436)) ([55b18e4](https://github.com/sunerpy/codegraph-rust/commit/55b18e4fa4437751d847668c1ffeb8cf995a7508))
* **explore:** keep every Flow route no other route beats and read CJK names ([#445](https://github.com/sunerpy/codegraph-rust/issues/445)) ([9bb1959](https://github.com/sunerpy/codegraph-rust/commit/9bb19598a965f48329bb41c84714be63fcddd6d5))
* **explore:** render a named definition before search hits and say which lines a window elides ([#442](https://github.com/sunerpy/codegraph-rust/issues/442)) ([5c631e0](https://github.com/sunerpy/codegraph-rust/commit/5c631e0aaf8fb14eb71f5d3934c6bcce222bda8d))
* **explore:** walk subtypes and supertypes apart and keep type-to-type references out of entry ranking ([#443](https://github.com/sunerpy/codegraph-rust/issues/443)) ([95f5eef](https://github.com/sunerpy/codegraph-rust/commit/95f5eef97e381ddee13b592db0afdc56e43b9e8c))
* **mcp:** answer a projectPath inside an indexed project from it and say when the index belongs to another worktree ([#459](https://github.com/sunerpy/codegraph-rust/issues/459)) ([c4199bf](https://github.com/sunerpy/codegraph-rust/commit/c4199bfbb3768cb94ab6d1b6106226f4edc74350))
* **mcp:** find a symbol written with its package or as a Nix option path ([#441](https://github.com/sunerpy/codegraph-rust/issues/441)) ([1a935b1](https://github.com/sunerpy/codegraph-rust/commit/1a935b1f80e7cef488a0816c032ed2dd7065fc59))
* **mcp:** list every call site of a caller, keep every language in a node answer and cut impact at a budget ([#444](https://github.com/sunerpy/codegraph-rust/issues/444)) ([667cca2](https://github.com/sunerpy/codegraph-rust/commit/667cca2259bd1a2bfb05fccff4cf7f73a3d15ae6))
* **mcp:** state explore's real maxFiles default and name tools as OpenCode lists them ([#439](https://github.com/sunerpy/codegraph-rust/issues/439)) ([709c16e](https://github.com/sunerpy/codegraph-rust/commit/709c16e449e6078ebe526b3df26bbc8ad9c2699b))
* **search:** split on FTS syntax, filter before each limit and cap a long query ([#440](https://github.com/sunerpy/codegraph-rust/issues/440)) ([01e9c23](https://github.com/sunerpy/codegraph-rust/commit/01e9c23d663aaddc5ffbf4b58bf37faf211d73b0))
* **watch:** notice a followed link that stops or starts resolving though no watched directory changed ([#460](https://github.com/sunerpy/codegraph-rust/issues/460)) ([8cbef42](https://github.com/sunerpy/codegraph-rust/commit/8cbef42848a1e3d377f546d7cf9d572c5f3f4e9c))
* **watch:** recheck a link whose name prune reads its target ([#462](https://github.com/sunerpy/codegraph-rust/issues/462)) ([cbe9ef8](https://github.com/sunerpy/codegraph-rust/commit/cbe9ef89f90fd5b51cb4a0630652fcf1d881ab47))


### Performance Improvements

* **resolve:** read synthesis match lines from a newline index ([#463](https://github.com/sunerpy/codegraph-rust/issues/463)) ([72d89fa](https://github.com/sunerpy/codegraph-rust/commit/72d89faa461272770d38d2f3b366d716cf3ebbea))
* **resolve:** run the synthesis passes in parallel ([#456](https://github.com/sunerpy/codegraph-rust/issues/456)) ([a7f8f79](https://github.com/sunerpy/codegraph-rust/commit/a7f8f7937e77560301f0fb67b0980ca49957691b))
* **store:** read a published index in place instead of copying it into memory ([#453](https://github.com/sunerpy/codegraph-rust/issues/453)) ([d7fb877](https://github.com/sunerpy/codegraph-rust/commit/d7fb87716f7c54a442a249d4874afd12128239f5))
* **watch:** re-resolve after a tsconfig edit only when what resolution reads changes ([#464](https://github.com/sunerpy/codegraph-rust/issues/464)) ([d0d6fd3](https://github.com/sunerpy/codegraph-rust/commit/d0d6fd32d4f5bdd009caa1b8c32104975038e7da))
* **watch:** rebuild the index when codegraph sync would re-extract most of it ([#454](https://github.com/sunerpy/codegraph-rust/issues/454)) ([ac3032b](https://github.com/sunerpy/codegraph-rust/commit/ac3032bf7e72a71864a40d5efaaa4a5be513cef9))

## [0.57.1](https://github.com/sunerpy/codegraph-rust/compare/v0.57.0...v0.57.1) (2026-12-09)


### Bug Fixes

* **cli:** refuse a two-separator path that names no share instead of reading it on the current drive ([#421](https://github.com/sunerpy/codegraph-rust/issues/421)) ([c3db60e](https://github.com/sunerpy/codegraph-rust/commit/c3db60e76a0923bf160d088e28cd21d87eb7cbc3))
* **cli:** status and read commands say which writer holds the index, and status --json takes a non-UTF-8 folder ([#415](https://github.com/sunerpy/codegraph-rust/issues/415)) ([bb30363](https://github.com/sunerpy/codegraph-rust/commit/bb30363c4386cdf37270efe46f80b85eb7f3007e))
* **cli:** the prompt hook skips system reminders and stays out while another process writes the index ([#413](https://github.com/sunerpy/codegraph-rust/issues/413)) ([f10667e](https://github.com/sunerpy/codegraph-rust/commit/f10667e40508e29e979919c7dc5b339982cd8ea6))
* **core:** ignore a deprioritize rule that globset can't compile instead of panicking ([#412](https://github.com/sunerpy/codegraph-rust/issues/412)) ([38c04de](https://github.com/sunerpy/codegraph-rust/commit/38c04de3fd41e14290360b512aba84d58a0af287))
* **daemon:** answer what a proxied session owes and exit with status 1 when its daemon goes away ([#425](https://github.com/sunerpy/codegraph-rust/issues/425)) ([8fe34ef](https://github.com/sunerpy/codegraph-rust/commit/8fe34ef90393c11dbc358597a71dd3a53dc44751))
* **daemon:** fold sidecars no connection holds when a read of the daemon's own index meets them ([#427](https://github.com/sunerpy/codegraph-rust/issues/427)) ([76aa05f](https://github.com/sunerpy/codegraph-rust/commit/76aa05fadd2fe11e3dbe43d129fd296b7b9075d4))
* **daemon:** keep a Windows session attached to its daemon past the first supervision check ([#424](https://github.com/sunerpy/codegraph-rust/issues/424)) ([caa0dd7](https://github.com/sunerpy/codegraph-rust/commit/caa0dd747a21056656061e2a8709293b0e674d39))
* **deps:** bump serde_json to 1.0.157 for RUSTSEC-2026-0649 and RUSTSEC-2026-0650 ([#416](https://github.com/sunerpy/codegraph-rust/issues/416)) ([5237002](https://github.com/sunerpy/codegraph-rust/commit/523700292cc1ac597dc14455dc56fa16bfebfbab))
* **installer:** keep the user's text and entries in instructions files and the Codex and Hermes configs ([#407](https://github.com/sunerpy/codegraph-rust/issues/407)) ([1c9a18e](https://github.com/sunerpy/codegraph-rust/commit/1c9a18edb21b40e5017fae0dae00ee3f1e168b56))
* **installer:** leave a linked or special agent file in place when a project uninstall would delete it ([#431](https://github.com/sunerpy/codegraph-rust/issues/431)) ([7e6c0e8](https://github.com/sunerpy/codegraph-rust/commit/7e6c0e8914c4c236abb1c2dd4328a2425f097c0a))
* **installer:** write through a linked instructions or config file instead of replacing the link ([#409](https://github.com/sunerpy/codegraph-rust/issues/409)) ([ea8e494](https://github.com/sunerpy/codegraph-rust/commit/ea8e4944f7062668fa53f52518a073ba83ddcf73))
* **install:** resolve the latest release from the releases/latest redirect before the API ([#423](https://github.com/sunerpy/codegraph-rust/issues/423)) ([2559012](https://github.com/sunerpy/codegraph-rust/commit/25590125764969ddaaad9aa3473f9e35794b0f1b))
* **mcp:** cut a long tool answer on a character boundary ([#405](https://github.com/sunerpy/codegraph-rust/issues/405)) ([11517ca](https://github.com/sunerpy/codegraph-rust/commit/11517cacf76f9625234e1e804b041660b55fee7b))
* **store:** create a new index folder only in the project folder the paths were resolved for ([#422](https://github.com/sunerpy/codegraph-rust/issues/422)) ([d85131f](https://github.com/sunerpy/codegraph-rust/commit/d85131f4cbaecf6d39c60a5b37e7b9ce0240f3d6))
* **store:** say what to check when SQLite cannot open the index ([#418](https://github.com/sunerpy/codegraph-rust/issues/418)) ([ec46dc6](https://github.com/sunerpy/codegraph-rust/commit/ec46dc6d5854c61272d5f458343c11a80710c8ea))
* **store:** take over a lockless index folder only in the resolved project folder ([#426](https://github.com/sunerpy/codegraph-rust/issues/426)) ([551e736](https://github.com/sunerpy/codegraph-rust/commit/551e736624e50a18d69b94312e4313ac91c72a9d))
* **sync:** converge with a fresh index when a framework or Lua loader change finds an indexed file gone ([#411](https://github.com/sunerpy/codegraph-rust/issues/411)) ([83220a5](https://github.com/sunerpy/codegraph-rust/commit/83220a5512bf430ad9b7a2f29d58a1551f49d477))
* **ui:** answer unreadable and unreachable files plainly, keep both of two concurrent saves, and say when a save replaced a trail ([#428](https://github.com/sunerpy/codegraph-rust/issues/428)) ([5b7b9af](https://github.com/sunerpy/codegraph-rust/commit/5b7b9af04209560a122bed6ccb3263b5b3f97953))
* **watch:** keep a pending sync on time and watch coverage honest after failed starts, read failures, mounts and permission changes ([#417](https://github.com/sunerpy/codegraph-rust/issues/417)) ([179d1c3](https://github.com/sunerpy/codegraph-rust/commit/179d1c3f5cbdb32daf59b2ece916855b86327a32))
* **watch:** take the full inventory when git status warns, and see a deleted indexed file git ignores ([#419](https://github.com/sunerpy/codegraph-rust/issues/419)) ([d776aa5](https://github.com/sunerpy/codegraph-rust/commit/d776aa5d82926b794633623c6c3ab05f60005f63))


### Performance Improvements

* **extract:** find a declaration's decorators without re-walking its siblings ([#408](https://github.com/sunerpy/codegraph-rust/issues/408)) ([60af4c6](https://github.com/sunerpy/codegraph-rust/commit/60af4c66382d3e27507ee19da44d194665259862))
* **store:** scan node names for an infix once per read-only open ([#410](https://github.com/sunerpy/codegraph-rust/issues/410)) ([1f10c68](https://github.com/sunerpy/codegraph-rust/commit/1f10c68fc3d580a5eb45e52ae54a8f0e2e5cc726))
* **watch:** probe unchanged files in parallel in a full inventory ([#414](https://github.com/sunerpy/codegraph-rust/issues/414)) ([48869df](https://github.com/sunerpy/codegraph-rust/commit/48869dfbf32b078fb6d53d78b2a180dff1ccf8d7))

## [0.57.0](https://github.com/sunerpy/codegraph-rust/compare/v0.56.3...v0.57.0) (2026-12-04)


### Features

* **mcp:** build the index on first use in a git repository root when CODEGRAPH_MCP_AUTO_INIT=1 is set ([#395](https://github.com/sunerpy/codegraph-rust/issues/395)) ([9cc340c](https://github.com/sunerpy/codegraph-rust/commit/9cc340c4148f2821e6792844467859e321f1952d))


### Bug Fixes

* **cli:** match affected --filter as a real glob and warn when printed lines may have moved ([#401](https://github.com/sunerpy/codegraph-rust/issues/401)) ([779a48a](https://github.com/sunerpy/codegraph-rust/commit/779a48a9c283433c47c791b3f215bed83ab920b5))
* **core:** refuse a share spelling the root guard read as a local folder ([#396](https://github.com/sunerpy/codegraph-rust/issues/396)) ([6e78f55](https://github.com/sunerpy/codegraph-rust/commit/6e78f55409a787035a4b4f56367a91b86f113526))
* **deps:** bump notify to 9 ([#394](https://github.com/sunerpy/codegraph-rust/issues/394)) ([a48d983](https://github.com/sunerpy/codegraph-rust/commit/a48d983c2c48fcf1d333b1242658c14b56330817))
* **index:** report a source file the index cannot read instead of failing the whole run ([#399](https://github.com/sunerpy/codegraph-rust/issues/399)) ([02739a3](https://github.com/sunerpy/codegraph-rust/commit/02739a38a4e83de09344f589969c4b23d9c0144e))
* **mcp:** read a Windows drive or share from a file URI root ([#390](https://github.com/sunerpy/codegraph-rust/issues/390)) ([6ca0943](https://github.com/sunerpy/codegraph-rust/commit/6ca09436c5d572e650dd89542e5e0e65b845397f))
* **resolve:** never digest or walk a control input that could leave the project root ([#393](https://github.com/sunerpy/codegraph-rust/issues/393)) ([08e98a2](https://github.com/sunerpy/codegraph-rust/commit/08e98a2d6d47474448bb4b9a97f50f3d45e89c46))
* **ui:** count routes in the route list, keep trails to their format, and open files named with % ([#400](https://github.com/sunerpy/codegraph-rust/issues/400)) ([0b7d8dd](https://github.com/sunerpy/codegraph-rust/commit/0b7d8dd61ad7845e063c3329d88d5a828d63575a))
* **watch:** judge ignore_dirs by whole directory names, as the index does ([#389](https://github.com/sunerpy/codegraph-rust/issues/389)) ([9326c49](https://github.com/sunerpy/codegraph-rust/commit/9326c49b7b439c40b0b46b609bf10f116ee68b40))
* **watch:** see changes in a project its repository ignores or a sparse checkout widened ([#398](https://github.com/sunerpy/codegraph-rust/issues/398)) ([654d0b1](https://github.com/sunerpy/codegraph-rust/commit/654d0b1e073ace316025ab0ba2a2927be4d2544a))

## [0.56.3](https://github.com/sunerpy/codegraph-rust/compare/v0.56.2...v0.56.3) (2026-12-03)


### Bug Fixes

* **cli:** init says when a rebuild is already running instead of starting another ([#381](https://github.com/sunerpy/codegraph-rust/issues/381)) ([002f428](https://github.com/sunerpy/codegraph-rust/commit/002f428a3a9187212223398c564bbef76e35657d))
* **cli:** verify self-update downloads against the release checksums ([#378](https://github.com/sunerpy/codegraph-rust/issues/378)) ([8bc7cfb](https://github.com/sunerpy/codegraph-rust/commit/8bc7cfb659baeda207869a0bd4301a240eb86005))
* **daemon:** attach only to a daemon that runs as this user ([#366](https://github.com/sunerpy/codegraph-rust/issues/366)) ([e578fbd](https://github.com/sunerpy/codegraph-rust/commit/e578fbd1961e64545b608b9a05b89c6a16b63d56))
* **daemon:** keep one daemon and one writer per project when its state files change ([#377](https://github.com/sunerpy/codegraph-rust/issues/377)) ([bdecca0](https://github.com/sunerpy/codegraph-rust/commit/bdecca010c0aefed2a7ac95952a6bc28ef51bf28))
* **deps:** drop the unmaintained chrono by taking rmcp 3.12 without default features ([#370](https://github.com/sunerpy/codegraph-rust/issues/370)) ([389fff7](https://github.com/sunerpy/codegraph-rust/commit/389fff7287087e467eae260348cedd56aec59b7d))
* **mcp:** end a session whose host stopped reading, and answer malformed tool arguments ([#382](https://github.com/sunerpy/codegraph-rust/issues/382)) ([a0ed98d](https://github.com/sunerpy/codegraph-rust/commit/a0ed98df38c82ebb6f01e2a877aaf6bf7502f502))
* **mcp:** escape control characters in the paths CodeGraph prints ([#383](https://github.com/sunerpy/codegraph-rust/issues/383)) ([5f7ff6b](https://github.com/sunerpy/codegraph-rust/commit/5f7ff6b8aa4f0974a9a9ede944a7d48d923dfc62))
* **mcp:** never open a sensitive folder as a project ([#375](https://github.com/sunerpy/codegraph-rust/issues/375)) ([0944047](https://github.com/sunerpy/codegraph-rust/commit/0944047f0b65ff5c635a90b2f36a3ba09361f2c7))
* **store:** rebuild an index whose database is not the one it published ([#379](https://github.com/sunerpy/codegraph-rust/issues/379)) ([a15e6c1](https://github.com/sunerpy/codegraph-rust/commit/a15e6c186734ab2b52847d359144e07aaed9b4d5))
* **store:** report a database swapped in beside leftover sidecars as replaced ([#384](https://github.com/sunerpy/codegraph-rust/issues/384)) ([6741dea](https://github.com/sunerpy/codegraph-rust/commit/6741deab8b40d79ab73fce6685d21ff55d068ca4))
* **watch:** forget vanished directories in a burst and let them wait the debounce ([#374](https://github.com/sunerpy/codegraph-rust/issues/374)) ([e2432d1](https://github.com/sunerpy/codegraph-rust/commit/e2432d132eb02a095aaa34a2b443c29f17679c27))
* **watch:** treat a reported removal under a vanished directory as that directory's removal ([#371](https://github.com/sunerpy/codegraph-rust/issues/371)) ([9975d8a](https://github.com/sunerpy/codegraph-rust/commit/9975d8a6b6dc81cffb65a02c83a9196d2e27a12e))

## [0.56.2](https://github.com/sunerpy/codegraph-rust/compare/v0.56.1...v0.56.2) (2026-12-01)


### Bug Fixes

* **index:** keep indexed paths and served source inside the project root ([#363](https://github.com/sunerpy/codegraph-rust/issues/363)) ([e3417d7](https://github.com/sunerpy/codegraph-rust/commit/e3417d75b7d1474d4c865e07446a4686053b2ae4))
* **index:** never write through a link inside the index directory ([#362](https://github.com/sunerpy/codegraph-rust/issues/362)) ([82c74a2](https://github.com/sunerpy/codegraph-rust/commit/82c74a20871ad93eda83809614d8650244460dca))
* **index:** read project configuration and index state only from regular files ([#360](https://github.com/sunerpy/codegraph-rust/issues/360)) ([97fa800](https://github.com/sunerpy/codegraph-rust/commit/97fa800d8e0a180348a01eb3b54c9a8b3e0d2f70))

## [0.56.1](https://github.com/sunerpy/codegraph-rust/compare/v0.56.0...v0.56.1) (2026-11-27)


### Bug Fixes

* **daemon:** shut sessions down through live streams and drop the deprecated split halves ([#354](https://github.com/sunerpy/codegraph-rust/issues/354)) ([9ff6295](https://github.com/sunerpy/codegraph-rust/commit/9ff62954749e0a7245307fcac57678d19ebd5e61))
* **deps:** take rustix 1.1.6 for RUSTSEC-2026-0486 and replace the yanked chacha20 0.10.1 ([#348](https://github.com/sunerpy/codegraph-rust/issues/348)) ([cdcee53](https://github.com/sunerpy/codegraph-rust/commit/cdcee538a6873b7721cf26c7b00109e4f8f1484a))
* **mcp:** ask the user before initializing a project that has no index ([#351](https://github.com/sunerpy/codegraph-rust/issues/351)) ([47f3e82](https://github.com/sunerpy/codegraph-rust/commit/47f3e8218571fea2835ba0e0068249b4b83ce03c))
* **resolve:** a paths wildcard whose prefix and suffix overlap an import no longer panics ([#358](https://github.com/sunerpy/codegraph-rust/issues/358)) ([17af313](https://github.com/sunerpy/codegraph-rust/commit/17af313206c572e788fcbbfda5ba3e10035e5d1f))
* **resolve:** keep the Cargo manifests resolution reads inside the project root ([#349](https://github.com/sunerpy/codegraph-rust/issues/349)) ([1c579c0](https://github.com/sunerpy/codegraph-rust/commit/1c579c00680134e74039d4c4e5e23ecf45d83421))

## [0.56.0](https://github.com/sunerpy/codegraph-rust/compare/v0.55.2...v0.56.0) (2026-11-26)


### Features

* **bench:** generate the Go standard-library method table ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **bench:** phase timings, a load guard, more candidates and sync runs in --ab ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **cli:** add codegraph context ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **cli:** print per-phase timings to stderr under CODEGRAPH_PHASE_TIMINGS ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** dynamic-dispatch links among the named symbols ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** Flow section and branch guards ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** gather the subgraph the way upstream walks it ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** rank files by graph relevance ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** skeletons for off-spine polymorphic siblings ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **explore:** weigh the flow spine in clusters and windows ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **extract:** custom Lua module loaders ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **extract:** every Go var and const spec is a node ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **extract:** Vue store collections and RTK Query endpoints and hooks ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **graph:** read call sites, triggers, loops and definitions for the viewer ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Angular navigation ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Angular routes and the components they render ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Angular template synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** ArkTS modules join the JavaScript import channel and ohpm packages ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** ArkUI attribute chains, decorators and state, emitter and router bridges ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** ASP.NET server framework, FastEndpoints and endpoint groups ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** axum and actix server frameworks and Cargo workspace crates ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** C and C++ function-pointer dispatch ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** C function-pointer tables in non-indexed includes ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** cross-tier channels and test requests ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Django, Flask and FastAPI server frameworks and route naming ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Erlang behaviours, macros, escripts and application resource files ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Expo Router ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Express and Astro server frameworks and route naming ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** framework edges name their resolver ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** framework-edge infrastructure ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Go func-field synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Go method owners and implicit implements ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Go server frameworks and URL-shaped routes ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** GoFrame routes and their controller methods ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** gRPC stub and gin middleware synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** imported JSX tags render what their module exports ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** interface dispatch synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** JSX render synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Laravel and Drupal server frameworks and route naming ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** look up Lua modules under the configured roots first ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** navigation-link synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Next.js file routes split from React ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Nix lexical scope, module imports and option paths ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** object registry synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Rails server framework and scoped routes ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** React Native, Expo modules, Fabric and Swift-ObjC bridges ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** React Router lazy loaders pick their page ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** React Router routes and navigation ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** redux-thunk, Celery, Spring, MediatR, Sidekiq and Laravel dispatch synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** render, override and expect/actual synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** route tables another file hands React Router ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** RTK Query, Pinia and Vuex dispatch synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Spring and Play server frameworks and Play routes files ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Svelte resolver and SvelteKit routing ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** SvelteKit page and loader synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** synthesis stage with incremental refresh ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** TanStack Router routes and navigation ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Terraform module boundaries, remote state and provider aliases ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Vapor server framework, SwiftUI and UIKit conventions ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Vue Router routes and navigation ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** Vue template synthesis ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **ui:** branch conditions on the Symbol and Flow rails ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **ui:** Screens and the transitions between them ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **ui:** Steps, effects and the reading in the code's order ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))


### Bug Fixes

* **deps:** take the security fixes of rusqlite, rmcp and quinn-udp ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **deps:** update cookie and url for two new RustSec advisories ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **extract:** a JSX tag in a .js file renders its component, as in .jsx ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **extract:** read each type of a Java heritage list ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **nestjs:** a test's bootstrap configures only its own app ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **nestjs:** conventions stay in their feature; global prefix and versioning ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **react:** hooks and contexts prefer own-file declarations and imports; typed styled components ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** an Erlang macro use binds only a -define of its name ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** an import alias is the nearest tsconfig's ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** an imported value's call reaches the class its file means ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** leave ambiguous redux-thunk and Sidekiq targets unlinked ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** take import candidates only from the indexed files ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **store:** refuse an index a newer schema wrote, offering uninit only where it would discard the index ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **store:** uninit discards a current index beside its tombstone ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** a call through an imported value follows its module's edits ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** a navigation call relinks when a route appears, goes or moves ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** a route follows the module it lazily loads when the module appears or changes ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** angular.json and nx.json are JavaScript control inputs ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** re-resolve what an added, removed or resized file moves ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **ui:** the Key, wide effect rows and condition labels fit the canvas ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **vue:** Nuxt routes only in Nuxt apps; a page route references its component ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **watch:** a directory moved into the project indexes its files ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **watch:** a go.mod change re-resolves the project's Go files ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))


### Performance Improvements

* **explore:** look up each symbol and walk each node once per request ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** read each scope's receiver declarations once per file ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** read the synthesis stage's file texts once, in parallel ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** resolve the next batch while the current one is written ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **resolve:** stop compiling patterns and splitting files per reference ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **store:** cache the edge and node lookups' statements ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **store:** keep unchanged synthesized edges when the stage replaces them ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** rerun only the synthesis passes whose inputs changed ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **sync:** rewire Terraform modules only when their wiring changes ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **synthesis:** read only what the Nix and Erlang passes use ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **watch:** skip the name retry when the framework passes restore what re-extraction left out ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))
* **watch:** sync one or two saved files after a short quiet window ([69afdf5](https://github.com/sunerpy/codegraph-rust/commit/69afdf51d64a89c6c5aa35058ebb5bd90b48b8ea))

## [0.55.2](https://github.com/sunerpy/codegraph-rust/compare/v0.55.1...v0.55.2) (2026-10-22)


### Bug Fixes

* **cli:** status reports a current index under the uninit tombstone ([139fb0a](https://github.com/sunerpy/codegraph-rust/commit/139fb0a25453cf0ae7ecdd4b79029d5283d8b1b8))
* **store:** an older version's uninit stays uninitialized ([139fb0a](https://github.com/sunerpy/codegraph-rust/commit/139fb0a25453cf0ae7ecdd4b79029d5283d8b1b8))
* **store:** only an explicit init rebuilds under the uninit tombstone ([139fb0a](https://github.com/sunerpy/codegraph-rust/commit/139fb0a25453cf0ae7ecdd4b79029d5283d8b1b8))
* **store:** uninit removes an index an older version built ([139fb0a](https://github.com/sunerpy/codegraph-rust/commit/139fb0a25453cf0ae7ecdd4b79029d5283d8b1b8))

## [0.55.1](https://github.com/sunerpy/codegraph-rust/compare/v0.55.0...v0.55.1) (2026-10-22)


### Bug Fixes

* **daemon:** upgrade an outdated index before the daemon starts serving it ([#330](https://github.com/sunerpy/codegraph-rust/issues/330)) ([b6f0106](https://github.com/sunerpy/codegraph-rust/commit/b6f010665e8a9e6ef726a158882cf549099908a5))

## [0.55.0](https://github.com/sunerpy/codegraph-rust/compare/v0.54.0...v0.55.0) (2026-10-21)


### Features

* **cli:** report files needing reindex and files with parse errors ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **core:** detect minified scripts by content and keep their symbols file-local ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** C and C++ preParse round 2, brace-derived scopes and types in declarations ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** CFML container tags, cfinterface, cfscript-in-tag re-parse and cfquery ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** CommonJS requires import their files ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** emit instantiations for object creation and literal construction ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** fold Vue, Svelte and Astro scripts into the component's file node ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** Go type aliases, defined types and standalone doc comments ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** Kotlin infix calls, Lombok members, Java enum bodies and C# accessor bodies ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** parse Flow-marked files as TSX with Flow syntax blanked ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** record class heritage for C#, Python, PHP, Objective-C, Go and Dart ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** same-file value references and static member reads ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** type-annotation references for Rust, Go, Java, Kotlin, Scala, C#, Swift, Dart and PHP ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** a call reaches the overload its arguments fit ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** C++ alias receivers, base classes by name lookup and macro-opened namespaces ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** Dart library visibility, import URIs, parts, getters, call chains and annotations ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** JavaScript namespace re-exports, default aliases and destructured call results ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** Python package re-exports, module members, pytest fixtures and Django managers ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** Swift extensions and conformance, Go receiver types, Rust variant paths ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **ui:** Map collapses pass-through folders and opens on the whole repo ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))


### Bug Fixes

* **daemon:** answer proxied initialize and tools/list as the direct server does ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **daemon:** replace a daemon left by an older install ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **dead-code:** unresolved decorators and lifecycle hooks count ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **deps:** update quinn-proto to 0.11.19, rustls to 0.23.46 and self_update to 1.3.1 ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **deps:** update rustls-webpki to 0.103.16 and webpki-roots to 1.0.10 ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** Shopify JSON is Liquid only inside a theme; references stay in their theme ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** stop indexing phantom macro functions ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** store the sniffed language on the file row ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **mcp:** bound the startup sub-project scan ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **mcp:** serve MCP 2026-07-28 sessions at a too-broad root ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **prompt-hook:** skip a prompt that is entirely an agent message ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **rank:** judge non-production folders by the layout above src/ ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** a C# call on an outside type reaches the project's extension method for it ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** an imports reference binds the file it names, never its own import statement ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** language rules for JavaScript, Python, Rust, Go, C/C++, JVM, C#, Swift, Objective-C, PHP, Ruby, Lua, R, Dart, CFML, Solidity and Erlang ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** name matching stops for receivers no project type explains, test suites and out-of-scope bindings ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** never offer import statements as name-match candidates ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **scan:** honor the repository's .git/info/exclude ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **serve:** keep a cold-start MCP session attached to the daemon it starts ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **sync:** JavaScript module surfaces and class supertypes converge with a full index ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **sync:** re-resolve dependents when tsconfig paths, package.json, C# project files, Cargo or pubspec manifests change ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **sync:** retry failed imports and qualified references when what they name appears ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **ui:** directed Flow finds its ends by exact names and prefers named routes ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **ui:** key viewer lists by id ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **ui:** move past a permission-denied viewer port ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **watch:** rescan the project when the watcher may have lost events ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **windows:** hide the console window of every git call ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))


### Performance Improvements

* **cli:** turn transparent huge pages off only for a full index ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **extract:** reuse one tree cursor per value-reference scan ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** keep name resolution linear when a repository repeats a name many times ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** keep only handles in the snapshot's node lists ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **resolve:** strip JavaScript comments without copying the text into characters ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **store:** keep resolved references so sync re-resolves dependents without re-extracting them ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **store:** stop memory-mapping the database during a full index ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))
* **sync:** extract the dependent files of a sync in parallel ([0796c8a](https://github.com/sunerpy/codegraph-rust/commit/0796c8a4010fbb5d7f8d157244498b6f4d8ee2b6))

## [0.54.0](https://github.com/sunerpy/codegraph-rust/compare/v0.53.3...v0.54.0) (2026-10-08)


### Features

* **init:** write a self-scoped .gitignore inside the index root ([c9924e4](https://github.com/sunerpy/codegraph-rust/commit/c9924e4ce626f273601e0cbc4fd0aec624ba4bd7))

## [0.53.3](https://github.com/sunerpy/codegraph-rust/compare/v0.53.2...v0.53.3) (2026-10-03)


### Bug Fixes

* **cli:** pad the kind column in search, callers, callees and impact ([#314](https://github.com/sunerpy/codegraph-rust/issues/314)) ([72eefae](https://github.com/sunerpy/codegraph-rust/commit/72eefae04610a326e74f6a2119a30c1e26ad4704))

## [0.53.2](https://github.com/sunerpy/codegraph-rust/compare/v0.53.1...v0.53.2) (2026-10-03)


### Performance Improvements

* **cli:** allocate through mimalloc in the musl release builds ([#310](https://github.com/sunerpy/codegraph-rust/issues/310)) ([a52a64c](https://github.com/sunerpy/codegraph-rust/commit/a52a64c6e1efdc34ccc997709ddb02616c69bcf8))

## [0.53.1](https://github.com/sunerpy/codegraph-rust/compare/v0.53.0...v0.53.1) (2026-10-03)


### Bug Fixes

* **resolve:** keep Rust method calls that lost their receiver off functions and std names ([#307](https://github.com/sunerpy/codegraph-rust/issues/307)) ([f9f96c3](https://github.com/sunerpy/codegraph-rust/commit/f9f96c33e1b4689a08bc4c0dce2a9ba755283341))

## [0.53.0](https://github.com/sunerpy/codegraph-rust/compare/v0.52.2...v0.53.0) (2026-10-03)


### Features

* **ui:** direction D design and a light theme ([#300](https://github.com/sunerpy/codegraph-rust/issues/300)) ([fee9ae7](https://github.com/sunerpy/codegraph-rust/commit/fee9ae78a78993dd677f0c0dfe643ca19e2e0aad))
* **ui:** serve the upstream browser viewer ([#298](https://github.com/sunerpy/codegraph-rust/issues/298)) ([143752a](https://github.com/sunerpy/codegraph-rust/commit/143752aabea7b3a7e888efea6c61323dbec14101))


### Bug Fixes

* **sync:** re-resolve every edge a name's candidate change can move ([#303](https://github.com/sunerpy/codegraph-rust/issues/303)) ([a35e065](https://github.com/sunerpy/codegraph-rust/commit/a35e065e7ab984aa00ef9d4d46d6b5f2334599d7))

## [0.52.2](https://github.com/sunerpy/codegraph-rust/compare/v0.52.1...v0.52.2) (2026-10-01)


### Bug Fixes

* **resolve:** bind store actions only inside stores a Zustand factory built ([ff52e5c](https://github.com/sunerpy/codegraph-rust/commit/ff52e5ceb7a73c13ca30c530b0b4447bebf8aea2))
* **resolve:** construct from a literal past initializer_list overloads ([ff52e5c](https://github.com/sunerpy/codegraph-rust/commit/ff52e5ceb7a73c13ca30c530b0b4447bebf8aea2))
* **resolve:** evaluate whole #if expressions three-valued ([ff52e5c](https://github.com/sunerpy/codegraph-rust/commit/ff52e5ceb7a73c13ca30c530b0b4447bebf8aea2))
* **resolve:** leave a method value with an unknowable receiver unresolved ([ff52e5c](https://github.com/sunerpy/codegraph-rust/commit/ff52e5ceb7a73c13ca30c530b0b4447bebf8aea2))
* **resolve:** treat only a whole-file #ifndef as an include guard ([ff52e5c](https://github.com/sunerpy/codegraph-rust/commit/ff52e5ceb7a73c13ca30c530b0b4447bebf8aea2))

## [0.52.1](https://github.com/sunerpy/codegraph-rust/compare/v0.52.0...v0.52.1) (2026-10-01)


### Bug Fixes

* **extract:** give same-line Vue script functions distinct ids ([#1349](https://github.com/sunerpy/codegraph-rust/issues/1349)) ([436791b](https://github.com/sunerpy/codegraph-rust/commit/436791b7f52ddf4e14fac9398f284d162c9cd0b9))
* **extract:** keep a store initializer's own calls on the store ([436791b](https://github.com/sunerpy/codegraph-rust/commit/436791b7f52ddf4e14fac9398f284d162c9cd0b9))
* **mcp:** never claim that gap markers name every elided symbol ([436791b](https://github.com/sunerpy/codegraph-rust/commit/436791b7f52ddf4e14fac9398f284d162c9cd0b9))
* **resolve:** prefer an explicit default binding over an exported component ([436791b](https://github.com/sunerpy/codegraph-rust/commit/436791b7f52ddf4e14fac9398f284d162c9cd0b9))

## [0.52.0](https://github.com/sunerpy/codegraph-rust/compare/v0.51.0...v0.52.0) (2026-10-01)


### Features

* **scan:** follow symlinked files and directories ([#935](https://github.com/sunerpy/codegraph-rust/issues/935)) ([a10ede3](https://github.com/sunerpy/codegraph-rust/commit/a10ede33df7e6e7169f2d64a7dc1d97289085264))
* **status:** answer pending changes from git's candidates when git sees every change ([#1878](https://github.com/sunerpy/codegraph-rust/issues/1878)) ([a572fb5](https://github.com/sunerpy/codegraph-rust/commit/a572fb55b405af98d1dac9d7931797792a8d5def))
* **watch:** follow the scan's symlinks with live watches ([#770](https://github.com/sunerpy/codegraph-rust/issues/770)) ([a10ede3](https://github.com/sunerpy/codegraph-rust/commit/a10ede33df7e6e7169f2d64a7dc1d97289085264))


### Bug Fixes

* **sync:** keep the files a full sync's own scan indexes ([#286](https://github.com/sunerpy/codegraph-rust/issues/286)) ([f23b0bd](https://github.com/sunerpy/codegraph-rust/commit/f23b0bdc74fd652e700f0c09351c142c0c30249e))
* **sync:** re-read files behind new, retargeted or unrecorded symlinks ([a10ede3](https://github.com/sunerpy/codegraph-rust/commit/a10ede33df7e6e7169f2d64a7dc1d97289085264))

## [0.51.0](https://github.com/sunerpy/codegraph-rust/compare/v0.50.3...v0.51.0) (2026-10-01)


### ⚠ BREAKING CHANGES

* **install:** always verify release archive checksums

### Features

* **cli:** accept line-numbered file selectors in node ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **cli:** group callers, callees and impact by definition and report truncation ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **cli:** report committed but unindexed changes in status and warn on collapsed parses ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **cli:** report how each caller or callee relates to the symbol ([227f1d2](https://github.com/sunerpy/codegraph-rust/commit/227f1d2e8c05f5a00a1f27c20bed644cd7788928))
* **extract:** index generator callables, TypeScript interface members, nested handlers, CommonJS exports and React handler hooks ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **extract:** index Python body docstrings ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **extract:** name curried-wrapper object members by their key ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **extract:** resolve C++ constructor calls and index pure virtual methods, Scala companions and Dart extension types ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **install:** honor CLAUDE_CONFIG_DIR and CODEX_HOME, write native OpenCode 2 entries and keep Explore loaded ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **mcp:** keep explicit projectPath projects live-synced through the shared daemon ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **resolve:** bind Zustand store actions through accessors, destructuring and selectors ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** record methods passed as callback values as function references ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **resolve:** resolve default-exported namespace objects and JSX handler values ([227f1d2](https://github.com/sunerpy/codegraph-rust/commit/227f1d2e8c05f5a00a1f27c20bed644cd7788928))


### Bug Fixes

* **c:** judge macro visibility in translation-unit order and merge constructor overloads ([34bc8dc](https://github.com/sunerpy/codegraph-rust/commit/34bc8dcc6b187e074ca700a6a4a2fccaeb8018b9))
* **cpp:** extract function-like macros and construct objects only where a declaration does ([34bc8dc](https://github.com/sunerpy/codegraph-rust/commit/34bc8dcc6b187e074ca700a6a4a2fccaeb8018b9))
* **daemon:** allow one long-lived writer per project with a kernel lock ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **daemon:** retry a Windows sharing violation when replacing daemon.pid ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **deps:** update rustls to 0.23.45 for RUSTSEC-2026-0285 ([79cb21c](https://github.com/sunerpy/codegraph-rust/commit/79cb21c81fe67ff9f49f21ec04915df74fa1f09f))
* **explore:** claim complete source only for sections that are complete ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** explain empty results with bounded lexical diagnostics ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** flag dynamic imports built from a template or concatenation ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **explore:** give a windowed cluster's head the whole room it can use ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** let a named file use the budget the response left unspent ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** name symbols elided by a file trim ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** pay named members before incidental ones across clusters ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** pin only the same-named file that defines the named symbols ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **explore:** return a qualified or line-anchored method's body ([678927c](https://github.com/sunerpy/codegraph-rust/commit/678927cd927923cc6703235726b55a898cbe6243))
* **extract:** bound every source read and skip MPEG-TS clips named .ts ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **extract:** keep same-line declarations that share a node id ([227f1d2](https://github.com/sunerpy/codegraph-rust/commit/227f1d2e8c05f5a00a1f27c20bed644cd7788928))
* **extract:** read Liquid tags inside {% liquid %} blocks ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **extract:** read MyBatis and iBatis mappers as upstream does ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **extract:** recover functions defined through single-argument C/C++ macros ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **graph:** re-expand a node reached nearer than before in depth-limited walks ([227f1d2](https://github.com/sunerpy/codegraph-rust/commit/227f1d2e8c05f5a00a1f27c20bed644cd7788928))
* **index:** refuse to retarget an initialized ancestor from an explicit child path ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **install:** always verify release archive checksums ([79cb21c](https://github.com/sunerpy/codegraph-rust/commit/79cb21c81fe67ff9f49f21ec04915df74fa1f09f))
* **installer:** keep detection read-only for configs it cannot parse ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **install:** point Windows shell users at the PowerShell installer ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **mcp:** a database file without a published index is not a root ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **prompt-hook:** cap injections at 9,000 bytes and skip task-notification envelopes ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **prompt-hook:** require corroboration for everyday como and wie ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **resolve:** bind implements to the interface of a value+interface pair ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** bind Rust self.method() to its impl owner and keep sealed JS modules off cross-file targets ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **resolve:** enforce cross-file visibility for C statics, private JVM/Swift/Scala/Dart/PHP, Go package-local and Rust module-private definitions ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **resolve:** follow object-literal member bindings lexically ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** keep unknown Python import members unresolved ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** read no file extraction would skip ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **resolve:** refuse unproven receivers for call results, bare JS and Go calls, this.field and awaited values ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **resolve:** reject unrelated cross-language matches ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** require receiver evidence for TS/JS member calls ([4231ee5](https://github.com/sunerpy/codegraph-rust/commit/4231ee51bf686df5df6625fed46ea873e00718dd))
* **resolve:** scope Python and Go method values by their receiver ([227f1d2](https://github.com/sunerpy/codegraph-rust/commit/227f1d2e8c05f5a00a1f27c20bed644cd7788928))
* **resolve:** stop function-like C/C++ macros and aggregates from fabricating calls ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **scan:** keep JVM packages named build under source roots ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **scan:** read the root .gitignore with git's rules in scan and watch ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **store:** rebind edges atomically during incremental sync ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))
* **sync:** report the pending references a healing sync resolved ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **watch:** keep a failed sync's batch and owed full reconcile ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **watch:** recover auto-sync after lock contention and report its health ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **wsl:** keep WSL off Windows' index on /mnt drives and explain the I/O error ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))


### Performance Improvements

* **resolve:** answer each file-existence probe once per pass ([bc301b9](https://github.com/sunerpy/codegraph-rust/commit/bc301b9c5ce772136b94d2148fa5bf90c651b881))
* **resolve:** build per-file source facts once per pass instead of rescanning files per reference ([f8e6039](https://github.com/sunerpy/codegraph-rust/commit/f8e6039fcfa8cac60582bf76ae50dcae4f4502aa))

## [0.50.3](https://github.com/sunerpy/codegraph-rust/compare/v0.50.2...v0.50.3) (2026-09-02)


### Bug Fixes

* **index:** unblock large multi-module indexing ([#267](https://github.com/sunerpy/codegraph-rust/issues/267)) ([540f742](https://github.com/sunerpy/codegraph-rust/commit/540f742cbd204e4b3c614ac690708790d579ed8b))

## [0.50.2](https://github.com/sunerpy/codegraph-rust/compare/v0.50.1...v0.50.2) (2026-09-01)


### Bug Fixes

* **cli:** align node lookup and command guidance ([#265](https://github.com/sunerpy/codegraph-rust/issues/265)) ([1258f3a](https://github.com/sunerpy/codegraph-rust/commit/1258f3af4720277a423e29487e83bb9da10d2a74))

## [0.50.1](https://github.com/sunerpy/codegraph-rust/compare/v0.50.0...v0.50.1) (2026-08-31)


### Bug Fixes

* **cli:** stabilize export and outdated status guidance ([6108538](https://github.com/sunerpy/codegraph-rust/commit/6108538b8c32efabaf975d70bbde58712037d84a))

## [0.50.0](https://github.com/sunerpy/codegraph-rust/compare/v0.49.0...v0.50.0) (2026-08-31)


### Features

* **cli:** complete wave 3 bootstrap and project discovery ([#258](https://github.com/sunerpy/codegraph-rust/issues/258)) ([4e0cbad](https://github.com/sunerpy/codegraph-rust/commit/4e0cbad8aa2225d133675235df290f6c262b8ba9))

## [0.49.0](https://github.com/sunerpy/codegraph-rust/compare/v0.48.3...v0.49.0) (2026-08-31)


### Features

* **search:** port upstream retrieval and ranking controls ([#255](https://github.com/sunerpy/codegraph-rust/issues/255)) ([036330c](https://github.com/sunerpy/codegraph-rust/commit/036330cfe26aae0e775d8847bc030414f9479013))

## [0.48.3](https://github.com/sunerpy/codegraph-rust/compare/v0.48.2...v0.48.3) (2026-08-31)


### Bug Fixes

* normalize alias roots on Windows ([f9ee631](https://github.com/sunerpy/codegraph-rust/commit/f9ee631891e121cf8780679364b864e5ce6e9a6d))
* normalize watcher roots on Windows ([4609c8f](https://github.com/sunerpy/codegraph-rust/commit/4609c8fa0eab29a319da5aa61e82b6c9dbfc48be))
* port upstream graph correctness and watcher reloads ([d42368c](https://github.com/sunerpy/codegraph-rust/commit/d42368c628820cfc49805d0384261e18e1c8e900))
* port upstream graph correctness and watcher reloads ([9d26c70](https://github.com/sunerpy/codegraph-rust/commit/9d26c70ab0c8999a327a54ae0f0d1de0abbe3e24))
* resolve watcher control paths physically ([6b6e0b5](https://github.com/sunerpy/codegraph-rust/commit/6b6e0b504551e2d7fc5ed0d9458f6a9c599d4320))

## [0.48.2](https://github.com/sunerpy/codegraph-rust/compare/v0.48.1...v0.48.2) (2026-08-31)


### Bug Fixes

* **extract:** guard deeply nested syntax trees ([#249](https://github.com/sunerpy/codegraph-rust/issues/249)) ([22f9753](https://github.com/sunerpy/codegraph-rust/commit/22f9753049d91ccad11ffb30184ee4799182b519))

## [0.48.1](https://github.com/sunerpy/codegraph-rust/compare/v0.48.0...v0.48.1) (2026-08-28)


### Bug Fixes

* **store:** allow shared leases on read-only indexes ([#246](https://github.com/sunerpy/codegraph-rust/issues/246)) ([399c70b](https://github.com/sunerpy/codegraph-rust/commit/399c70bb5e6c85f68c0ee842fd877e30be2d9624))

## [0.48.0](https://github.com/sunerpy/codegraph-rust/compare/v0.47.5...v0.48.0) (2026-08-28)


### Features

* **installer:** support Zuno and refresh instructions ([#244](https://github.com/sunerpy/codegraph-rust/issues/244)) ([24670e2](https://github.com/sunerpy/codegraph-rust/commit/24670e2c54f716f690397d57454eb5b5e8c139a3))

## [0.47.5](https://github.com/sunerpy/codegraph-rust/compare/v0.47.4...v0.47.5) (2026-08-27)


### Bug Fixes

* **resolve:** avoid cloning snapshot nodes during resolution ([#242](https://github.com/sunerpy/codegraph-rust/issues/242)) ([fe9f0a7](https://github.com/sunerpy/codegraph-rust/commit/fe9f0a730d6d0253cbe692c49106a42c32af2109))

## [0.47.4](https://github.com/sunerpy/codegraph-rust/compare/v0.47.3...v0.47.4) (2026-08-27)


### Bug Fixes

* **cli:** keep init recovery logs out of progress ([#240](https://github.com/sunerpy/codegraph-rust/issues/240)) ([9c3313b](https://github.com/sunerpy/codegraph-rust/commit/9c3313b3b863b672270e8f3be83791ea19e5436b))

## [0.47.3](https://github.com/sunerpy/codegraph-rust/compare/v0.47.2...v0.47.3) (2026-08-27)


### Bug Fixes

* **resolve:** cache parallel snapshot lookups ([#237](https://github.com/sunerpy/codegraph-rust/issues/237)) ([2b51d68](https://github.com/sunerpy/codegraph-rust/commit/2b51d687bdd1e0cf843bcc0e80afc6e20a1c505b))

## [0.47.2](https://github.com/sunerpy/codegraph-rust/compare/v0.47.1...v0.47.2) (2026-08-27)


### Bug Fixes

* **cli:** expose search subcommand ([#235](https://github.com/sunerpy/codegraph-rust/issues/235)) ([d137412](https://github.com/sunerpy/codegraph-rust/commit/d137412285fd9f5d719195ff5bcb3c8305e088ee))

## [0.47.1](https://github.com/sunerpy/codegraph-rust/compare/v0.47.0...v0.47.1) (2026-08-26)


### Bug Fixes

* **cli:** suppress logger startup banner ([#233](https://github.com/sunerpy/codegraph-rust/issues/233)) ([0f4de74](https://github.com/sunerpy/codegraph-rust/commit/0f4de74c9c8ee0eed06586db81497bc8dfc0b3a1))

## [0.47.0](https://github.com/sunerpy/codegraph-rust/compare/v0.46.3...v0.47.0) (2026-08-26)


### Features

* **cli:** preview agent skill updates ([#231](https://github.com/sunerpy/codegraph-rust/issues/231)) ([f40afdc](https://github.com/sunerpy/codegraph-rust/commit/f40afdcc7132675e30b5ae24ec46792381f7f72f))

## [0.46.3](https://github.com/sunerpy/codegraph-rust/compare/v0.46.2...v0.46.3) (2026-08-23)


### Bug Fixes

* **resolve:** infer a Rust local's type when its `let` is written with spaces ([#229](https://github.com/sunerpy/codegraph-rust/issues/229)) ([b0d07e9](https://github.com/sunerpy/codegraph-rust/commit/b0d07e907282299f4da0885956f3cd6aa21f3469))

## [0.46.2](https://github.com/sunerpy/codegraph-rust/compare/v0.46.1...v0.46.2) (2026-08-22)


### Bug Fixes

* **resolve:** a lone same-named method is not evidence of the receiver's type ([#226](https://github.com/sunerpy/codegraph-rust/issues/226)) ([1c180a4](https://github.com/sunerpy/codegraph-rust/commit/1c180a40325b5ed59ea1e944c257e31cd5c6524e))

## [0.46.1](https://github.com/sunerpy/codegraph-rust/compare/v0.46.0...v0.46.1) (2026-08-20)


### Bug Fixes

* **explore:** render the symbol you asked for, and charge what you spend ([#223](https://github.com/sunerpy/codegraph-rust/issues/223)) ([31326cb](https://github.com/sunerpy/codegraph-rust/commit/31326cb4915c09549f8ec0cb4e37359cb7ea652d))

## [0.46.0](https://github.com/sunerpy/codegraph-rust/compare/v0.45.0...v0.46.0) (2026-08-20)


### Features

* **extract:** detect generated files by their content banner ([#220](https://github.com/sunerpy/codegraph-rust/issues/220)) ([9e75fed](https://github.com/sunerpy/codegraph-rust/commit/9e75fed7e75042ae7e8887c42ad251c520b0df00))

## [0.45.0](https://github.com/sunerpy/codegraph-rust/compare/v0.44.1...v0.45.0) (2026-08-20)


### Features

* **resolve:** bind Tauri commands to their invoke call sites ([#217](https://github.com/sunerpy/codegraph-rust/issues/217)) ([4ef013b](https://github.com/sunerpy/codegraph-rust/commit/4ef013baf224fbe99ced3977af36e822ff6dafa2))

## [0.44.1](https://github.com/sunerpy/codegraph-rust/compare/v0.44.0...v0.44.1) (2026-08-20)


### Bug Fixes

* **resolve:** bind imported members, cross-module Go calls and initializers ([#215](https://github.com/sunerpy/codegraph-rust/issues/215)) ([ffb97d1](https://github.com/sunerpy/codegraph-rust/commit/ffb97d188db749fd7f6f2c85335b7530de6f4071))

## [0.44.0](https://github.com/sunerpy/codegraph-rust/compare/v0.43.3...v0.44.0) (2026-08-20)


### Features

* **extract:** model unions, unit structs and COM interfaces as containers ([#213](https://github.com/sunerpy/codegraph-rust/issues/213)) ([0b365ed](https://github.com/sunerpy/codegraph-rust/commit/0b365ed0e304fbd37665a4c09bc797720c904fd5))

## [0.43.3](https://github.com/sunerpy/codegraph-rust/compare/v0.43.2...v0.43.3) (2026-08-19)


### Bug Fixes

* **resolve:** stop binding calls, imports and supertypes to coincidences ([#211](https://github.com/sunerpy/codegraph-rust/issues/211)) ([b9daa8d](https://github.com/sunerpy/codegraph-rust/commit/b9daa8dc56e56dce453001cd4715743f60cae271))

## [0.43.2](https://github.com/sunerpy/codegraph-rust/compare/v0.43.1...v0.43.2) (2026-08-19)


### Bug Fixes

* **rank:** share one file-classification signal across every surface ([#209](https://github.com/sunerpy/codegraph-rust/issues/209)) ([87dc548](https://github.com/sunerpy/codegraph-rust/commit/87dc548417b0d71512a08405acfd4d0a3a119f8b))

## [0.43.1](https://github.com/sunerpy/codegraph-rust/compare/v0.43.0...v0.43.1) (2026-08-16)


### Bug Fixes

* **zed:** use the codegraph-mcp extension id ([#206](https://github.com/sunerpy/codegraph-rust/issues/206)) ([49a9635](https://github.com/sunerpy/codegraph-rust/commit/49a963560add8c5b138a7230323ae072ce36c0d7))

## [0.43.0](https://github.com/sunerpy/codegraph-rust/compare/v0.42.10...v0.43.0) (2026-08-16)


### Features

* **zed:** rename the extension id and reap superseded binaries ([#203](https://github.com/sunerpy/codegraph-rust/issues/203)) ([188b8b6](https://github.com/sunerpy/codegraph-rust/commit/188b8b68304ba801f4d4c26e113f00c2941f0048))


### Bug Fixes

* **init:** recover a lockless index root instead of dead-ending ([#204](https://github.com/sunerpy/codegraph-rust/issues/204)) ([5175f2a](https://github.com/sunerpy/codegraph-rust/commit/5175f2a12f3c855fb1e3f61bff5c988bd7565e74))

## [0.42.10](https://github.com/sunerpy/codegraph-rust/compare/v0.42.9...v0.42.10) (2026-08-07)


### Bug Fixes

* **sync:** refresh only the reference sites a change can reach ([#201](https://github.com/sunerpy/codegraph-rust/issues/201)) ([5e34385](https://github.com/sunerpy/codegraph-rust/commit/5e34385e3cc21a47b8c6bc6360b889d82c42b025))

## [0.42.9](https://github.com/sunerpy/codegraph-rust/compare/v0.42.8...v0.42.9) (2026-08-04)


### Bug Fixes

* **index:** recover an index whose project was moved or copied ([#199](https://github.com/sunerpy/codegraph-rust/issues/199)) ([8935fba](https://github.com/sunerpy/codegraph-rust/commit/8935fba9800c002f68fca535e71e27e45ece413c))

## [0.42.8](https://github.com/sunerpy/codegraph-rust/compare/v0.42.7...v0.42.8) (2026-08-04)


### Bug Fixes

* **typescript:** follow export aliases and .js specifiers to their source ([#196](https://github.com/sunerpy/codegraph-rust/issues/196)) ([4a17919](https://github.com/sunerpy/codegraph-rust/commit/4a1791926cc55bca8f7a1f2b2030b130d7ed52ef))

## [0.42.7](https://github.com/sunerpy/codegraph-rust/compare/v0.42.6...v0.42.7) (2026-08-04)


### Bug Fixes

* **cli:** name the real state when an index is unreadable ([#194](https://github.com/sunerpy/codegraph-rust/issues/194)) ([20e3f9d](https://github.com/sunerpy/codegraph-rust/commit/20e3f9dac1ee1859076c37faa385c9c2189f7cba))

## [0.42.6](https://github.com/sunerpy/codegraph-rust/compare/v0.42.5...v0.42.6) (2026-08-03)


### Bug Fixes

* **kotlin:** emit callable signatures ([#192](https://github.com/sunerpy/codegraph-rust/issues/192)) ([81628f2](https://github.com/sunerpy/codegraph-rust/commit/81628f265c8f757905f9638b71e4a7fd51665bc5))

## [0.42.5](https://github.com/sunerpy/codegraph-rust/compare/v0.42.4...v0.42.5) (2026-08-03)


### Bug Fixes

* **index:** put the index back in .codegraph ([#190](https://github.com/sunerpy/codegraph-rust/issues/190)) ([5aff695](https://github.com/sunerpy/codegraph-rust/commit/5aff695fecd5a8d0a336ebbd49ad949fa91279dd))

## [0.42.4](https://github.com/sunerpy/codegraph-rust/compare/v0.42.3...v0.42.4) (2026-08-02)


### Bug Fixes

* **python:** resolve bare class references to their classes ([#186](https://github.com/sunerpy/codegraph-rust/issues/186)) ([3b33028](https://github.com/sunerpy/codegraph-rust/commit/3b330281f84ed6079f4ce6c0e5344323cc5f20b7))

## [0.42.3](https://github.com/sunerpy/codegraph-rust/compare/v0.42.2...v0.42.3) (2026-08-01)


### Bug Fixes

* **store:** bound the WAL a killed session leaves behind ([#184](https://github.com/sunerpy/codegraph-rust/issues/184)) ([09a4b4e](https://github.com/sunerpy/codegraph-rust/commit/09a4b4e9d183dabc22ae32c39c4bec9fdba5b696))

## [0.42.2](https://github.com/sunerpy/codegraph-rust/compare/v0.42.1...v0.42.2) (2026-08-01)


### Bug Fixes

* **mcp:** earn the freshness and coverage claims instead of defaulting to them ([#181](https://github.com/sunerpy/codegraph-rust/issues/181)) ([0a2506c](https://github.com/sunerpy/codegraph-rust/commit/0a2506c58604ee2d9747c184e4036f3e84e0595c))

## [0.42.1](https://github.com/sunerpy/codegraph-rust/compare/v0.42.0...v0.42.1) (2026-08-01)


### Bug Fixes

* **installer:** stop the Codex TOML editor from destroying user config ([#178](https://github.com/sunerpy/codegraph-rust/issues/178)) ([88e7773](https://github.com/sunerpy/codegraph-rust/commit/88e77730c3ed61e17db56e601c11f46755daafd5))

## [0.42.0](https://github.com/sunerpy/codegraph-rust/compare/v0.41.0...v0.42.0) (2026-07-31)


### Features

* **mcp:** upgrade rmcp to 3.0.1 and serve MCP 2026-07-28 ([#177](https://github.com/sunerpy/codegraph-rust/issues/177)) ([e2604a5](https://github.com/sunerpy/codegraph-rust/commit/e2604a5b619946c4282db5abd90724ee6a0ab64f))
* surface stdio MCP processes and fix Godot reading gaps ([#175](https://github.com/sunerpy/codegraph-rust/issues/175)) ([3e60eba](https://github.com/sunerpy/codegraph-rust/commit/3e60eba833f9c1f64e34e398d5ffd0c66b9d271d))

## [0.41.0](https://github.com/sunerpy/codegraph-rust/compare/v0.40.4...v0.41.0) (2026-07-30)


### Features

* sync portable fixes from upstream colby v1.5.0 ([#173](https://github.com/sunerpy/codegraph-rust/issues/173)) ([5d795a5](https://github.com/sunerpy/codegraph-rust/commit/5d795a5729c98da0728ecfcf85c02523397297c9))

## [0.40.4](https://github.com/sunerpy/codegraph-rust/compare/v0.40.3...v0.40.4) (2026-07-24)


### Bug Fixes

* **watch:** clear ambient git env so repo detection honors current_dir ([#171](https://github.com/sunerpy/codegraph-rust/issues/171)) ([9a9e67f](https://github.com/sunerpy/codegraph-rust/commit/9a9e67fca7629f2d39741ab62af7ce48a2643d4a))

## [0.40.3](https://github.com/sunerpy/codegraph-rust/compare/v0.40.2...v0.40.3) (2026-07-24)


### Bug Fixes

* **react:** avoid UTF-8 boundary panics ([#167](https://github.com/sunerpy/codegraph-rust/issues/167)) ([ff0d504](https://github.com/sunerpy/codegraph-rust/commit/ff0d504662f835d04fa3ae56ce4390c1780d8f87))

## [0.40.2](https://github.com/sunerpy/codegraph-rust/compare/v0.40.1...v0.40.2) (2026-07-20)


### Bug Fixes

* **watch:** prevent native watcher handle leaks ([#165](https://github.com/sunerpy/codegraph-rust/issues/165)) ([a469ae4](https://github.com/sunerpy/codegraph-rust/commit/a469ae4d811a7d35a7036b73fddbac5f6157fccd))

## [0.40.1](https://github.com/sunerpy/codegraph-rust/compare/v0.40.0...v0.40.1) (2026-07-19)


### Bug Fixes

* **installer:** trim codegraph skill description under Codex's 1024-char limit ([#163](https://github.com/sunerpy/codegraph-rust/issues/163)) ([bc7fc3b](https://github.com/sunerpy/codegraph-rust/commit/bc7fc3b1c716c63f58ba674f6f47f496b208a30d))

## [0.40.0](https://github.com/sunerpy/codegraph-rust/compare/v0.39.0...v0.40.0) (2026-07-17)


### Features

* **godot:** resolve UID-form autoloads and unify resource impact queries ([#161](https://github.com/sunerpy/codegraph-rust/issues/161)) ([b005a18](https://github.com/sunerpy/codegraph-rust/commit/b005a180285946934216ccdca1eb3bcdf6e9b981))

## [0.39.0](https://github.com/sunerpy/codegraph-rust/compare/v0.38.0...v0.39.0) (2026-07-16)


### Features

* **extraction:** index CFML (.cfc/.cfm/.cfs) at the extraction tier ([#159](https://github.com/sunerpy/codegraph-rust/issues/159)) ([8bb07fa](https://github.com/sunerpy/codegraph-rust/commit/8bb07fafcff1a14d02c796774e76eaab9692c281))

## [0.38.0](https://github.com/sunerpy/codegraph-rust/compare/v0.37.0...v0.38.0) (2026-07-16)


### Features

* **extraction:** index Erlang (.erl/.hrl) at the extraction tier ([#157](https://github.com/sunerpy/codegraph-rust/issues/157)) ([a6f2ad7](https://github.com/sunerpy/codegraph-rust/commit/a6f2ad7c2a1768e2e00baf67033e6c674a187425))

## [0.37.0](https://github.com/sunerpy/codegraph-rust/compare/v0.36.0...v0.37.0) (2026-07-15)


### Features

* **extraction:** index Terraform/HCL (.tf/.tfvars/.tofu) at the extraction tier ([#155](https://github.com/sunerpy/codegraph-rust/issues/155)) ([456b316](https://github.com/sunerpy/codegraph-rust/commit/456b3167c731b2cd5d640bf8722b6230baffa365))

## [0.36.0](https://github.com/sunerpy/codegraph-rust/compare/v0.35.0...v0.36.0) (2026-07-14)


### Features

* **extraction:** index Nix (.nix) at the extraction tier ([#153](https://github.com/sunerpy/codegraph-rust/issues/153)) ([3e03e6a](https://github.com/sunerpy/codegraph-rust/commit/3e03e6a5cafff637f3ab7490d7c9fa56845b61b1))

## [0.35.0](https://github.com/sunerpy/codegraph-rust/compare/v0.34.0...v0.35.0) (2026-07-14)


### Features

* **extraction:** index Solidity (.sol) at the extraction tier ([#151](https://github.com/sunerpy/codegraph-rust/issues/151)) ([beebae7](https://github.com/sunerpy/codegraph-rust/commit/beebae778349102ed3bed47441797ffe70413e31))

## [0.34.0](https://github.com/sunerpy/codegraph-rust/compare/v0.33.0...v0.34.0) (2026-07-14)


### Features

* **extraction:** index ArkTS (.ets) at the extraction tier ([#149](https://github.com/sunerpy/codegraph-rust/issues/149)) ([9a65702](https://github.com/sunerpy/codegraph-rust/commit/9a657025fd51a911a053852e93efe8f9520c9408))

## [0.33.0](https://github.com/sunerpy/codegraph-rust/compare/v0.32.0...v0.33.0) (2026-07-14)


### Features

* **extraction:** index Metal (.metal) and CUDA (.cu/.cuh) via the C++ grammar ([#147](https://github.com/sunerpy/codegraph-rust/issues/147)) ([dfd2b90](https://github.com/sunerpy/codegraph-rust/commit/dfd2b909f45284e7eec55db12887fb3000eda81e))

## [0.32.0](https://github.com/sunerpy/codegraph-rust/compare/v0.31.1...v0.32.0) (2026-07-14)


### Features

* **prompt-hook:** gate context injection by confidence tier ([#145](https://github.com/sunerpy/codegraph-rust/issues/145)) ([9dd4557](https://github.com/sunerpy/codegraph-rust/commit/9dd45570a659e3d034afc620277f17765b08a519))

## [0.31.1](https://github.com/sunerpy/codegraph-rust/compare/v0.31.0...v0.31.1) (2026-07-14)


### Performance Improvements

* **resolve:** bound resolution-tail memory on very large graphs ([#143](https://github.com/sunerpy/codegraph-rust/issues/143)) ([696c681](https://github.com/sunerpy/codegraph-rust/commit/696c681ca0e95dbb8ec6d53a9509c295e4ad380c))

## [0.31.0](https://github.com/sunerpy/codegraph-rust/compare/v0.30.1...v0.31.0) (2026-07-14)


### Features

* **cpp:** namespace-qualified names, template-arg calls, UE class recovery, .h detection ([#141](https://github.com/sunerpy/codegraph-rust/issues/141)) ([1dbc1d5](https://github.com/sunerpy/codegraph-rust/commit/1dbc1d56b1bd05473ebb5d29c2aa2c4a28d6b223))

## [0.30.1](https://github.com/sunerpy/codegraph-rust/compare/v0.30.0...v0.30.1) (2026-07-14)


### Bug Fixes

* **php:** resolve method calls through $this-&gt; property on its declared type ([#139](https://github.com/sunerpy/codegraph-rust/issues/139)) ([9581bc2](https://github.com/sunerpy/codegraph-rust/commit/9581bc2ed96b034d1980585a88c6cb74f1391c86))

## [0.30.0](https://github.com/sunerpy/codegraph-rust/compare/v0.29.1...v0.30.0) (2026-07-14)


### Features

* **config:** add `include` to force gitignored first-party source into the index ([#137](https://github.com/sunerpy/codegraph-rust/issues/137)) ([69a5a2b](https://github.com/sunerpy/codegraph-rust/commit/69a5a2b5fe24764b4d6b01b87c42d51306b13f20))

## [0.29.1](https://github.com/sunerpy/codegraph-rust/compare/v0.29.0...v0.29.1) (2026-07-14)


### Bug Fixes

* heal interrupted indexes on sync and harden daemon lifecycle + WAL ([#135](https://github.com/sunerpy/codegraph-rust/issues/135)) ([fe3d899](https://github.com/sunerpy/codegraph-rust/commit/fe3d89989347036974459607a34833e21799ca70))

## [0.29.0](https://github.com/sunerpy/codegraph-rust/compare/v0.28.4...v0.29.0) (2026-07-10)


### Features

* complete Godot static-graph reverse edges and add CLI explore/node ([#133](https://github.com/sunerpy/codegraph-rust/issues/133)) ([158a1e0](https://github.com/sunerpy/codegraph-rust/commit/158a1e0988c38cf9f8b6e330bf71e3af6ef2b6b0))

## [0.28.4](https://github.com/sunerpy/codegraph-rust/compare/v0.28.3...v0.28.4) (2026-07-10)


### Bug Fixes

* **ci:** gate release publish on the tag commit's CI and de-flake reopen test ([#131](https://github.com/sunerpy/codegraph-rust/issues/131)) ([81fcb83](https://github.com/sunerpy/codegraph-rust/commit/81fcb8387d08ff572f40366f88bab07df33c51af))

## [0.28.3](https://github.com/sunerpy/codegraph-rust/compare/v0.28.2...v0.28.3) (2026-07-10)


### Bug Fixes

* **cli:** serve MCP handshake immediately on cold start ([#129](https://github.com/sunerpy/codegraph-rust/issues/129)) ([d0d7298](https://github.com/sunerpy/codegraph-rust/commit/d0d72986fe6617b7cc0730cb26bedc6d5f37098f))

## [0.28.2](https://github.com/sunerpy/codegraph-rust/compare/v0.28.1...v0.28.2) (2026-07-09)


### Bug Fixes

* **cli:** authenticate self-update with GITHUB_TOKEN/GH_TOKEN and hint on rate limit ([#127](https://github.com/sunerpy/codegraph-rust/issues/127)) ([e62dc5c](https://github.com/sunerpy/codegraph-rust/commit/e62dc5cdd5a7506b345ae1d851373c67506a29d1))

## [0.28.1](https://github.com/sunerpy/codegraph-rust/compare/v0.28.0...v0.28.1) (2026-07-07)


### Bug Fixes

* **cli:** list affected files in codegraph affected output ([#125](https://github.com/sunerpy/codegraph-rust/issues/125)) ([e32620f](https://github.com/sunerpy/codegraph-rust/commit/e32620fde6724b46b1ea3ad1e63d05f6d3516a32))

## [0.28.0](https://github.com/sunerpy/codegraph-rust/compare/v0.27.0...v0.28.0) (2026-07-07)


### Features

* **mcp:** rescue a callable's buried signature types in explore ([#1064](https://github.com/sunerpy/codegraph-rust/issues/1064)) ([#123](https://github.com/sunerpy/codegraph-rust/issues/123)) ([7afa2f9](https://github.com/sunerpy/codegraph-rust/commit/7afa2f90fda2adc7e96170989339dcd4b8df67c2))

## [0.27.0](https://github.com/sunerpy/codegraph-rust/compare/v0.26.0...v0.27.0) (2026-07-07)


### Features

* **extract:** extract C++ class/struct inheritance incl. templated bases ([#1043](https://github.com/sunerpy/codegraph-rust/issues/1043)) ([#121](https://github.com/sunerpy/codegraph-rust/issues/121)) ([3657f15](https://github.com/sunerpy/codegraph-rust/commit/3657f1573c4a9195b55dc67caea74ef6e3d1a0f5))

## [0.26.0](https://github.com/sunerpy/codegraph-rust/compare/v0.25.6...v0.26.0) (2026-07-06)


### Features

* **resolve:** infer method-call receiver types across languages and prefer same-file targets ([#119](https://github.com/sunerpy/codegraph-rust/issues/119)) ([d807080](https://github.com/sunerpy/codegraph-rust/commit/d807080d98b2ae3eb50be1a85df918e3cebd03f2))

## [0.25.6](https://github.com/sunerpy/codegraph-rust/compare/v0.25.5...v0.25.6) (2026-07-06)


### Bug Fixes

* **extract:** extract Ruby receiver.method calls and record .new instantiation ([#1110](https://github.com/sunerpy/codegraph-rust/issues/1110)) ([#117](https://github.com/sunerpy/codegraph-rust/issues/117)) ([468446a](https://github.com/sunerpy/codegraph-rust/commit/468446a4ea1646074e14b7b1d09c8abaad04390d))

## [0.25.5](https://github.com/sunerpy/codegraph-rust/compare/v0.25.4...v0.25.5) (2026-07-06)


### Bug Fixes

* **extract:** recover garbled C++ names, skip forward decls, and record stack construction ([#115](https://github.com/sunerpy/codegraph-rust/issues/115)) ([530270c](https://github.com/sunerpy/codegraph-rust/commit/530270ca289a10f18cf954fc535d9493fadb24c3))

## [0.25.4](https://github.com/sunerpy/codegraph-rust/compare/v0.25.3...v0.25.4) (2026-07-06)


### Bug Fixes

* **graph:** complete edge sets and correct node limits in traversal ([#1086](https://github.com/sunerpy/codegraph-rust/issues/1086), [#1087](https://github.com/sunerpy/codegraph-rust/issues/1087), [#1089](https://github.com/sunerpy/codegraph-rust/issues/1089), [#1090](https://github.com/sunerpy/codegraph-rust/issues/1090)) ([#113](https://github.com/sunerpy/codegraph-rust/issues/113)) ([58b25d2](https://github.com/sunerpy/codegraph-rust/commit/58b25d2517149a18cd91e019d608779775bf0868))

## [0.25.3](https://github.com/sunerpy/codegraph-rust/compare/v0.25.2...v0.25.3) (2026-07-06)


### Bug Fixes

* **cli:** stop nonsensical query score %, exclude Android res/, back off failing auto-sync ([#111](https://github.com/sunerpy/codegraph-rust/issues/111)) ([14d1004](https://github.com/sunerpy/codegraph-rust/commit/14d10041cc5a45f540989201d0f10896b9e2cca8))

## [0.25.2](https://github.com/sunerpy/codegraph-rust/compare/v0.25.1...v0.25.2) (2026-07-06)


### Bug Fixes

* **store:** dedup edges with a UNIQUE identity index ([#1034](https://github.com/sunerpy/codegraph-rust/issues/1034)) ([#109](https://github.com/sunerpy/codegraph-rust/issues/109)) ([a7d4883](https://github.com/sunerpy/codegraph-rust/commit/a7d4883ab43832cf09e3ff230323b32fcbd87f76))

## [0.25.1](https://github.com/sunerpy/codegraph-rust/compare/v0.25.0...v0.25.1) (2026-07-06)


### Bug Fixes

* **godot:** resolve autoload calls and signal handlers, unify impact with audit ([#107](https://github.com/sunerpy/codegraph-rust/issues/107)) ([2d933a5](https://github.com/sunerpy/codegraph-rust/commit/2d933a5b38afe48358ae55687e65061314fb1a1b))

## [0.25.0](https://github.com/sunerpy/codegraph-rust/compare/v0.24.0...v0.25.0) (2026-07-05)


### Features

* **mcp:** migrate to the official rmcp SDK with async daemon, HTTP mode, and 95% coverage ([#105](https://github.com/sunerpy/codegraph-rust/issues/105)) ([56f757b](https://github.com/sunerpy/codegraph-rust/commit/56f757b4990c57b3ae5647559f4c01d62e205f99))

## [0.24.0](https://github.com/sunerpy/codegraph-rust/compare/v0.23.1...v0.24.0) (2026-07-01)


### Features

* **godot:** static graph fixes — res:// paths, ClassName.member resolution & qualified queries, impact input, reasons.target ([#103](https://github.com/sunerpy/codegraph-rust/issues/103)) ([364ebd8](https://github.com/sunerpy/codegraph-rust/commit/364ebd8cd0935db551c009d877026658307089b6))

## [0.23.1](https://github.com/sunerpy/codegraph-rust/compare/v0.23.0...v0.23.1) (2026-07-01)


### Bug Fixes

* **cli:** skip self-update download prompt when already on the latest version ([#101](https://github.com/sunerpy/codegraph-rust/issues/101)) ([2244c62](https://github.com/sunerpy/codegraph-rust/commit/2244c628f72f4c96ba77e0284f345b9fde802572))

## [0.23.0](https://github.com/sunerpy/codegraph-rust/compare/v0.22.0...v0.23.0) (2026-07-01)


### Features

* **godot:** richer edge subkinds and verifyPlan for the static graph ([#99](https://github.com/sunerpy/codegraph-rust/issues/99)) ([0c51ff3](https://github.com/sunerpy/codegraph-rust/commit/0c51ff3a8e3748a38eb6301f27d9b38fc22160dc))

## [0.22.0](https://github.com/sunerpy/codegraph-rust/compare/v0.21.0...v0.22.0) (2026-07-01)


### Features

* **installer:** add Trae and Qoder targets, read-only global Kiro entry, IDE docs ([#97](https://github.com/sunerpy/codegraph-rust/issues/97)) ([6b14f0e](https://github.com/sunerpy/codegraph-rust/commit/6b14f0e4057ae413936cf5ca655387f8a5d15bcc))

## [0.21.0](https://github.com/sunerpy/codegraph-rust/compare/v0.20.1...v0.21.0) (2026-06-30)


### Features

* **mcp:** always expose tools and require projectPath when no default project ([#94](https://github.com/sunerpy/codegraph-rust/issues/94)) ([#95](https://github.com/sunerpy/codegraph-rust/issues/95)) ([f4ec1bc](https://github.com/sunerpy/codegraph-rust/commit/f4ec1bc8e95bf728023fc8a7de835e511d9afd16))

## [0.20.1](https://github.com/sunerpy/codegraph-rust/compare/v0.20.0...v0.20.1) (2026-06-28)


### Bug Fixes

* **daemon:** enrich watcher sync log with timestamp, filenames, and counts ([#92](https://github.com/sunerpy/codegraph-rust/issues/92)) ([7a29cc4](https://github.com/sunerpy/codegraph-rust/commit/7a29cc4bb8fc97494022f47450be062efae6b1b3))

## [0.20.0](https://github.com/sunerpy/codegraph-rust/compare/v0.19.0...v0.20.0) (2026-06-28)


### Features

* port colby v1.1.2 (readOnlyHint, daemon FS fallback, name-ceiling, exclude, swift computed props) ([#90](https://github.com/sunerpy/codegraph-rust/issues/90)) ([c7e828a](https://github.com/sunerpy/codegraph-rust/commit/c7e828afbe52d873b1de46881607b5095044dddd))

## [0.19.0](https://github.com/sunerpy/codegraph-rust/compare/v0.18.0...v0.19.0) (2026-06-28)


### Features

* **graph:** add Godot edge subkind, impact target/verify-plan, orphan confidence ([#88](https://github.com/sunerpy/codegraph-rust/issues/88)) ([270a5e6](https://github.com/sunerpy/codegraph-rust/commit/270a5e693d397b3a9e4b86c4a3c7d725bfe7b0f6))

## [0.18.0](https://github.com/sunerpy/codegraph-rust/compare/v0.17.0...v0.18.0) (2026-06-27)


### Features

* **cli:** add files --language, audit include/exclude, impact edgeKind, accurate symbol count ([#87](https://github.com/sunerpy/codegraph-rust/issues/87)) ([8b07975](https://github.com/sunerpy/codegraph-rust/commit/8b0797578e1204d7d0aaa69cd17c1c16b0209c75))


### Bug Fixes

* **graph:** stop audit --dangling reporting bare signal methods as missing paths ([#85](https://github.com/sunerpy/codegraph-rust/issues/85)) ([091b3f3](https://github.com/sunerpy/codegraph-rust/commit/091b3f39983cf4c94d9a8bd3ce9baedc89775314))

## [0.17.0](https://github.com/sunerpy/codegraph-rust/compare/v0.16.1...v0.17.0) (2026-06-27)


### Features

* **graph:** add read-only Godot resource audit (orphan/dangling/impact) ([#82](https://github.com/sunerpy/codegraph-rust/issues/82)) ([7f80b0f](https://github.com/sunerpy/codegraph-rust/commit/7f80b0f10314951a5e9f808ca3ec0138c97834b0))
* **resolve:** add opt-in Godot idFields DSL indexing via godot:id sentinels ([#84](https://github.com/sunerpy/codegraph-rust/issues/84)) ([54bf901](https://github.com/sunerpy/codegraph-rust/commit/54bf901ec89dc97e1dd75fe36e1d02caa4e3ec06))

## [0.16.1](https://github.com/sunerpy/codegraph-rust/compare/v0.16.0...v0.16.1) (2026-06-26)


### Bug Fixes

* **daemon:** reap detached daemon child to avoid zombie ([#80](https://github.com/sunerpy/codegraph-rust/issues/80)) ([bc1d828](https://github.com/sunerpy/codegraph-rust/commit/bc1d828a7cd4f94e81f24c7e6f376ef3e73e96de))

## [0.16.0](https://github.com/sunerpy/codegraph-rust/compare/v0.15.8...v0.16.0) (2026-06-26)


### Features

* **cli:** add init --target to wire project-level editor MCP config ([#78](https://github.com/sunerpy/codegraph-rust/issues/78)) ([7301477](https://github.com/sunerpy/codegraph-rust/commit/7301477077ae712a52c295baa987ab623b291507))

## [0.15.8](https://github.com/sunerpy/codegraph-rust/compare/v0.15.7...v0.15.8) (2026-06-26)


### Bug Fixes

* **installer:** never write a broken global Kiro --path ([#76](https://github.com/sunerpy/codegraph-rust/issues/76)) ([2572eb2](https://github.com/sunerpy/codegraph-rust/commit/2572eb28f1ab1e976e84c44d03ace71d0077b026))

## [0.15.7](https://github.com/sunerpy/codegraph-rust/compare/v0.15.6...v0.15.7) (2026-06-26)


### Bug Fixes

* **mcp:** scope Kiro MCP to project path and guard home-root indexing ([#74](https://github.com/sunerpy/codegraph-rust/issues/74)) ([fd0c049](https://github.com/sunerpy/codegraph-rust/commit/fd0c04948b2679e0648ab6aa153529d54a2b9d95))

## [0.15.6](https://github.com/sunerpy/codegraph-rust/compare/v0.15.5...v0.15.6) (2026-06-25)


### Bug Fixes

* **mcp:** start daemon after client root adoption ([#72](https://github.com/sunerpy/codegraph-rust/issues/72)) ([7fd0ef8](https://github.com/sunerpy/codegraph-rust/commit/7fd0ef81dab8e9a2057a2f543a30e50e1b7102b0))

## [0.15.5](https://github.com/sunerpy/codegraph-rust/compare/v0.15.4...v0.15.5) (2026-06-25)


### Bug Fixes

* **mcp:** discover client roots for home-launched servers ([#70](https://github.com/sunerpy/codegraph-rust/issues/70)) ([f7e1813](https://github.com/sunerpy/codegraph-rust/commit/f7e1813cd5196f96ba11431f02424361e66842b1))

## [0.15.4](https://github.com/sunerpy/codegraph-rust/compare/v0.15.3...v0.15.4) (2026-06-25)


### Bug Fixes

* **cli:** never run daemon/catch-up when launched at $HOME or filesystem root ([#68](https://github.com/sunerpy/codegraph-rust/issues/68)) ([cf34500](https://github.com/sunerpy/codegraph-rust/commit/cf3450026725b6070bd8b16e1bc546fe46edbcc5))

## [0.15.3](https://github.com/sunerpy/codegraph-rust/compare/v0.15.2...v0.15.3) (2026-06-25)


### Bug Fixes

* **daemon:** setsid the detached daemon so init reaps it (no zombie) ([#66](https://github.com/sunerpy/codegraph-rust/issues/66)) ([8d8d26e](https://github.com/sunerpy/codegraph-rust/commit/8d8d26e341ffc8b58756046685be9a7ebbc89029))

## [0.15.2](https://github.com/sunerpy/codegraph-rust/compare/v0.15.1...v0.15.2) (2026-06-25)


### Bug Fixes

* **watch,mcp:** never watch $HOME, prune nested ignore dirs, adopt MCP workspace root ([#64](https://github.com/sunerpy/codegraph-rust/issues/64)) ([be63060](https://github.com/sunerpy/codegraph-rust/commit/be630608f4fb31315c033a875e6f54edfe099d11))

## [0.15.1](https://github.com/sunerpy/codegraph-rust/compare/v0.15.0...v0.15.1) (2026-06-25)


### Bug Fixes

* self-update jumps to latest + watcher prunes ignored dirs (inotify exhaustion / slow MCP startup) ([#62](https://github.com/sunerpy/codegraph-rust/issues/62)) ([da10bd7](https://github.com/sunerpy/codegraph-rust/commit/da10bd7c2a81d157aea6528e6d042c5ca4d6b062))

## [0.15.0](https://github.com/sunerpy/codegraph-rust/compare/v0.14.0...v0.15.0) (2026-06-25)


### Features

* **extract:** ignore Godot .godot/ and addons/ dirs by default ([#60](https://github.com/sunerpy/codegraph-rust/issues/60)) ([8a2dffa](https://github.com/sunerpy/codegraph-rust/commit/8a2dffa326645f82fc6c2a4b53f81267b4c67bee))

## [0.14.0](https://github.com/sunerpy/codegraph-rust/compare/v0.13.0...v0.14.0) (2026-06-25)


### Features

* **graph:** report Godot dynamic reachability instead of false dead-code ([#56](https://github.com/sunerpy/codegraph-rust/issues/56)) ([18d0e2b](https://github.com/sunerpy/codegraph-rust/commit/18d0e2bbd4a73d8f92bcabdb5c8f90acfff54018))
* **resolve:** optional Godot resource DSL hook + Godot docs (L5) ([#58](https://github.com/sunerpy/codegraph-rust/issues/58)) ([de7e5f6](https://github.com/sunerpy/codegraph-rust/commit/de7e5f621f0139dbedd8744553edcbcb4619357d))


### Bug Fixes

* **resolve:** anchor Godot from="." scene connections to the root node ([#59](https://github.com/sunerpy/codegraph-rust/issues/59)) ([2a33e62](https://github.com/sunerpy/codegraph-rust/commit/2a33e62440cb121356b9fbb33bc35dc9d42075b6))

## [0.13.0](https://github.com/sunerpy/codegraph-rust/compare/v0.12.1...v0.13.0) (2026-06-25)


### Features

* **godot:** dynamic GDScript edges + fix determinism flake (L3) ([#53](https://github.com/sunerpy/codegraph-rust/issues/53)) ([2d1e53c](https://github.com/sunerpy/codegraph-rust/commit/2d1e53c1b55d37631e4bfda7464519f16fb0d088))
* **godot:** file ingestion + GodotResolver + project.godot autoload graph (L1) ([#49](https://github.com/sunerpy/codegraph-rust/issues/49)) ([2ecfe5a](https://github.com/sunerpy/codegraph-rust/commit/2ecfe5ab05e4ed9285de45f82b3fc1bd526e1564))
* **godot:** parse .tscn scenes and .tres resources (L2/L4) ([#52](https://github.com/sunerpy/codegraph-rust/issues/52)) ([1269003](https://github.com/sunerpy/codegraph-rust/commit/1269003d1a28da52d9ea026296b6f74a991528b8))
* **resolve:** resolve Godot autoload access cross-file via roster-gated resolve() ([#54](https://github.com/sunerpy/codegraph-rust/issues/54)) ([564fc58](https://github.com/sunerpy/codegraph-rust/commit/564fc58c7b39117042b9939e32bf57a34fddd760))


### Bug Fixes

* **daemon:** bound MCP proxy hello read so a wedged daemon socket never hangs the handshake ([#55](https://github.com/sunerpy/codegraph-rust/issues/55)) ([50580e3](https://github.com/sunerpy/codegraph-rust/commit/50580e3fa7e53c6dbadf82cba5fd8d3075a68a12))

## [0.12.1](https://github.com/sunerpy/codegraph-rust/compare/v0.12.0...v0.12.1) (2026-06-25)


### Bug Fixes

* **mcp:** assert serverInfo.version dynamically so release bumps never break golden ([#45](https://github.com/sunerpy/codegraph-rust/issues/45)) ([1138fe7](https://github.com/sunerpy/codegraph-rust/commit/1138fe7f0c90de1d5421ed1ad2f357f6719dc03e))

## [0.12.0](https://github.com/sunerpy/codegraph-rust/compare/v0.11.0...v0.12.0) (2026-06-25)


### Features

* **installer:** codegraph skill install/update/uninstall/status across 8 agents ([#43](https://github.com/sunerpy/codegraph-rust/issues/43)) ([0c6164f](https://github.com/sunerpy/codegraph-rust/commit/0c6164fe050ce864372ced6e3ff2f5a1eb480b05))

## [0.11.0](https://github.com/sunerpy/codegraph-rust/compare/v0.10.0...v0.11.0) (2026-06-25)


### Features

* **daemon:** shared detached daemon with live file-watch incremental re-index ([#41](https://github.com/sunerpy/codegraph-rust/issues/41)) ([ee9de19](https://github.com/sunerpy/codegraph-rust/commit/ee9de19145ba7827691cc284d1ca7eae2966da75))

## [0.10.0](https://github.com/sunerpy/codegraph-rust/compare/v0.9.0...v0.10.0) (2026-06-24)


### Features

* **extract:** add GDScript (.gd) language support ([#38](https://github.com/sunerpy/codegraph-rust/issues/38)) ([74d799a](https://github.com/sunerpy/codegraph-rust/commit/74d799a1e01248e6e5254202682d322ad5820b85))

## [0.9.0](https://github.com/sunerpy/codegraph-rust/compare/v0.8.0...v0.9.0) (2026-06-24)


### Features

* **index:** real parse progress and parse/persist streaming overlap ([cec7f9a](https://github.com/sunerpy/codegraph-rust/commit/cec7f9ab6ec83921cf70c6900cfef0116948d5b8))

## [0.8.0](https://github.com/sunerpy/codegraph-rust/compare/v0.7.0...v0.8.0) (2026-06-23)


### Features

* **index:** parallelize parsing and reference resolution ([5692768](https://github.com/sunerpy/codegraph-rust/commit/56927686f402a325bc9e4cf984a3b84cf199643f))

## [0.7.0](https://github.com/sunerpy/codegraph-rust/compare/v0.6.0...v0.7.0) (2026-06-23)


### Features

* **index:** show per-phase progress with elapsed time ([1fa33e9](https://github.com/sunerpy/codegraph-rust/commit/1fa33e900bf3a03f2f732f5882833ebc0ee16ff2))

## [0.6.0](https://github.com/sunerpy/codegraph-rust/compare/v0.5.3...v0.6.0) (2026-06-23)


### Features

* **index:** styled progress bar for index and sync ([6abc762](https://github.com/sunerpy/codegraph-rust/commit/6abc7628f6fdf24f2ac4ff41dd00759237d3eb9a))

## [0.5.3](https://github.com/sunerpy/codegraph-rust/compare/v0.5.2...v0.5.3) (2026-06-22)


### Bug Fixes

* **deps:** bump quinn-proto to 0.11.15 for RUSTSEC-2026-0185 ([c6a1c4c](https://github.com/sunerpy/codegraph-rust/commit/c6a1c4c53f5a2ba899e3dd9813b392e4dea6681b))

## [0.5.2](https://github.com/sunerpy/codegraph-rust/compare/v0.5.1...v0.5.2) (2026-06-22)


### Bug Fixes

* **cli:** default serve --mcp project to the current directory ([26be9df](https://github.com/sunerpy/codegraph-rust/commit/26be9df27a2061fe58b5f939230dc693ef42796b))

## [0.5.1](https://github.com/sunerpy/codegraph-rust/compare/v0.5.0...v0.5.1) (2026-06-22)


### Bug Fixes

* **cli:** enable self_update zip extraction for Windows releases ([d4f7766](https://github.com/sunerpy/codegraph-rust/commit/d4f776691bcd2832b2b1727003cada8c2017a712))

## [0.5.0](https://github.com/sunerpy/codegraph-rust/compare/v0.4.0...v0.5.0) (2026-06-22)


### Features

* **cli:** one-command shell completion install (completions --install) ([c7961b7](https://github.com/sunerpy/codegraph-rust/commit/c7961b7cfe137060d3783ff178f47f6dea9041c4))

## [0.4.0](https://github.com/sunerpy/codegraph-rust/compare/v0.3.0...v0.4.0) (2026-06-22)


### Features

* **install:** one-liner install scripts, Windows ARM64 target, completions, release gating, slim READMEs ([#17](https://github.com/sunerpy/codegraph-rust/issues/17)) ([9504080](https://github.com/sunerpy/codegraph-rust/commit/95040800bbe5be6d34a5ee9e80c0322a496cc716))

## [0.3.0](https://github.com/sunerpy/codegraph-rust/compare/v0.2.1...v0.3.0) (2026-06-22)


### Features

* **daemon:** cross-platform Windows support via named-pipe IPC ([f742a43](https://github.com/sunerpy/codegraph-rust/commit/f742a43fa3a21fd504ad3f86de3e8e2793ca9971))

## [0.2.1](https://github.com/sunerpy/codegraph-rust/compare/v0.2.0...v0.2.1) (2026-06-22)


### Bug Fixes

* **build:** drop pinned inter-crate version requirements so workspace bumps build ([#13](https://github.com/sunerpy/codegraph-rust/issues/13)) ([e836c0f](https://github.com/sunerpy/codegraph-rust/commit/e836c0f5225d21671eda66d2a35384e27c54b0fe))

## [0.2.0](https://github.com/sunerpy/codegraph-rust/compare/v0.1.2...v0.2.0) (2026-06-22)


### Features

* **cli:** add version + self-update commands and parameterized installer tests ([#11](https://github.com/sunerpy/codegraph-rust/issues/11)) ([62bb65d](https://github.com/sunerpy/codegraph-rust/commit/62bb65dd5c5f92265693b173d9e188ed216eb713))

## [0.1.2](https://github.com/sunerpy/codegraph-rust/compare/v0.1.1...v0.1.2) (2026-06-22)


### Bug Fixes

* **installer:** preserve comments and key order when editing agent configs ([#9](https://github.com/sunerpy/codegraph-rust/issues/9)) ([844388a](https://github.com/sunerpy/codegraph-rust/commit/844388af82a7d57b074678f7c5326441aec8d041))

## [0.1.1](https://github.com/sunerpy/codegraph-rust/compare/v0.1.0...v0.1.1) (2026-06-21)


### Bug Fixes

* **installer:** never overwrite JSONC agent configs on parse failure ([#6](https://github.com/sunerpy/codegraph-rust/issues/6)) ([0843ff0](https://github.com/sunerpy/codegraph-rust/commit/0843ff0f9a5b1f55ec29dbd8206795e73df7b416))

## [0.1.0](https://github.com/sunerpy/codegraph-rust/compare/v0.1.0...v0.1.0) (2026-06-21)


### Features

* codegraph-rs 0.1.0 — deterministic tree-sitter + SQLite/FTS5 code knowledge graph ([d1ebef0](https://github.com/sunerpy/codegraph-rust/commit/d1ebef0be8e8b461a12a1ba7326069e96a1ae33b))
