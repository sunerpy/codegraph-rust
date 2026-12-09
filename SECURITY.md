# Security Policy

## Supported versions

Security fixes are applied to the current `main` branch and the newest published
release. Older releases do not receive guaranteed backports. Upgrade to the
newest verified release before reporting an issue already fixed on `main`.

## Report a vulnerability privately

Do **not** open a public issue for a vulnerability or include exploit details in
a public discussion. Use GitHub Private Vulnerability Reporting:

<https://github.com/sunerpy/codegraph-rust/security/advisories/new>

Include, when available:

- affected version, commit, platform, and installation method;
- minimal reproduction and expected/observed behavior;
- impact and required attacker capabilities;
- whether the issue crosses a project-root, filesystem, process, MCP/HTTP, agent
  configuration, archive/checksum, or release boundary;
- logs with secrets and personal paths removed;
- a proposed fix or regression test, if you have one.

You should receive an acknowledgement within seven days. Disclosure timing will
be coordinated after the report is reproduced and a fix/release path exists.
Please do not publish details before that coordination completes.

## Security boundaries

CodeGraph performs static analysis and reads source in the selected project. Its
index is not a sandbox and should be protected like derived source code. MCP
clients and local HTTP users receive source excerpts and graph data according to
the project path they request.

The project aims to keep managed paths within the selected project, reject
ambiguous resolution, keep MCP stdout protocol-clean, verify release checksums,
and fail closed on unsafe stale source or inconsistent state. These properties do
not make untrusted repositories safe to execute: do not run project scripts,
build hooks, or generated binaries merely to index source.

CodeGraph does not open a sensitive folder as a project: a system folder itself,
a credential or configuration folder in the home directory (such as `~/.ssh`,
`~/.aws` or `~/.config`) or anything inside one, and on Windows a UNC or device
path. MCP tools and sessions, the prompt hook, the viewer and the daemon refuse
such a folder whether a path names it directly, through a link or in another
spelling. `codegraph init` and `codegraph index` build no index in it, and
`codegraph sync` leaves an index an earlier version built there as it is and
names `codegraph uninit --force` to remove that index
([`docs/mcp.md`](docs/mcp.md#sensitive-folders)). The check applies to the
project root, not to the files a scan reaches through a link: a link inside an
ordinary project to such a folder is followed when indexing, as the next
paragraph describes.

Source that CodeGraph returns to MCP, HTTP and CLI clients is limited to files
inside the project root. A stored path must stay inside the root lexically, and
the file it names must resolve inside the root through the links on disk; a file
that fails either check is reported as not served
([`docs/mcp.md`](docs/mcp.md#source-outside-the-project-root)). On Linux and
macOS, a file whose name contains a backslash is not indexed. A link inside the
project to a directory outside it is still followed when indexing: the files
behind it are indexed under the link's path, and their names, signatures
(including a variable's initial value) and docstrings appear in search and other
list results. Their source bodies are not returned.

A project install (`codegraph install --local`, `codegraph init --target`, and
the `--local` uninstall and skill commands, `skill status` among them) reads,
writes and deletes an agent's files only where they really are inside the
project and outside git metadata there (`.git`), and reads only regular files:
a file or folder in the project that is a link leading outside it or into
`.git`, whether or not the folder it leads into is there yet, and a file that is
or leads to a FIFO, a socket or a device, is left unread and unchanged, and a
command that would read, change or delete a file there says so
([`docs/cli.md`](docs/cli.md#codegraph-install--uninstall--wire-up-ai-agents)).
The check is made before each read, write and deletion. It does not cover
another process that replaces a folder or a link in the project while the
install runs, nor hard links: a file in the project that is a hard link to a
file elsewhere is read as the project's own. A global install reads and writes
through a link to wherever it leads.

An MCP session attaches only to a project daemon that runs as the same
operating-system user and names the same project in its hello, and a daemon
serves only clients that run as its own user. The daemon's Unix socket is
private to its owner (mode `0600`), and its Windows named pipe admits only its
owner. On Windows a session opens the pipe at the identification level, so
whoever listens at the name can learn which user connected but cannot act as
that user. A session that cannot prove who listens at its project's rendezvous
sends it nothing and serves the project in-process
([`docs/mcp.md`](docs/mcp.md#daemon--live-watch)). Processes of the same user
are one trust domain: the check does not separate them.

For ordinary bugs and hardening ideas with no confidential exploit details, use
the public issue templates.
