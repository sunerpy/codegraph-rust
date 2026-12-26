# Browser viewer (`codegraph ui`)

`codegraph ui` opens a local, read-only reader of a project's existing index in
the browser: a symbol with its callers, source and callees side by side, a file's
outline and imports, the call path between two symbols, the repository as a map
of modules, a type's hierarchy, the code nothing reaches, the places to start
reading an unfamiliar project, an app's screens and the ways between them, and
what happens from a screen, an endpoint or a function. It is a Rust port of the
upstream colbymchenry/codegraph `v1.6.1` viewer, with Steps, Screens and the
conditions on call sites taken from upstream `e8ddc4e2`: the frontend is
upstream's `ui/` (Svelte 5 + Vite, MIT, see [`ui/LICENSE`](../ui/LICENSE)),
restyled to the selected design ([`design/viewer-d.md`](design/viewer-d.md),
direction D) with a dark and a light theme, and the JSON API behind it is the
`codegraph-ui` crate.

`ui` and its alias `web` are listed in `--help` and run without any setting.
Earlier releases refused them unless `CODEGRAPH_UI=1` was set; the variable is
now ignored. Upstream still gates its viewer that way
([Differences from upstream](#differences-from-upstream)).

```bash
codegraph ui                    # the indexed project you are standing in
codegraph ui ~/code/my-app      # a specific indexed project
codegraph ui --port 8080        # one specific port (fails if it is taken)
codegraph ui --no-open          # print the URL; do not open a browser
codegraph ui --read-only        # refuse every write, saved trails included
```

`[path]` walks up to the nearest directory with an index, like the lifecycle
commands. Without `--port` the viewer takes 4747, or the next free one of the 20
ports after it. It walks past a port in use, and past one the system refuses
where the next may be allowed: on Windows any refused port (another program
holds it exclusively, or it is in a reserved range, which
`netsh int ipv4 show excludedportrange protocol=tcp` lists), elsewhere one from
1024 up; below 1024 off Windows the refusal is the privileged-port rule and the
walk stops there. An explicit `--port` never moves, and its error names the
platform's reason. `CODEGRAPH_BROWSER=<command>`
picks the browser that opens, `CODEGRAPH_BROWSER=none` (or `0`, `false`, `off`)
opens none. On Windows a command ending in `.cmd` or `.bat` runs as itself and
gets the URL as one argument, quoted when it needs quoting (a token URL does),
which a batch file reads with `%~1`. Name a batch shim with its `.cmd` or
`.bat` extension: any other command runs through `cmd /c`, which cuts an
unquoted token URL at its `=`, and a bare `open.cmd` in the current folder is
not found. `Ctrl+C` or `SIGTERM` stops it: open streams end first, then the
server drains.

## What it reads, and what it writes

The viewer opens an index that already exists — it never creates, migrates,
indexes or syncs one. Every API request opens the published index read-only
(`Store::open_for_read`, the same leased open the MCP engine uses) and drops it
when it answers, so a rebuild between two requests is simply picked up by the
next one. With no index it answers `no-index` (HTTP 503) with the command that
fixes it; an index this binary cannot read (an older extraction, a build in
progress, a newer format) is `index-unusable` with its own remedy.

The one thing it writes is a **saved trail**: a walk through the graph that a
reader named and kept. Trails are JSON files under the index root it resolved,
`<index root>/ui/trails/<slug>.json` — `.codegraph/ui/trails/` by default, and
under the override when `CODEGRAPH_DIR` selects another index directory. A save
writes a temp file beside the target and renames it. The trail directory must
lie in the real project root even before it exists: the nearest part of its path
that does exist has to resolve inside the root, and a dangling link there is
refused, so a save never creates `trails/` outside the project. The temp file is
`<slug>.json.<pid>.<random>.tmp`, created exclusively, so it is never written
through a link and no entry at a name the save could predict makes it fail; a
name that is taken anyway is passed over for a new one, up to three times. On
Unix it is created with mode `0600`, so a trail, which records its author's
name, is readable by its owner only, also after a save replaces it; the index
files beside it keep the default permissions. A checkout shared through group
permissions therefore does not let another user read one's trails.
Listing reads each `<slug>.json` only as a regular file of at most 64 KiB,
opened without following a link; a link, a larger file or any other entry is
skipped and counted in the response's `skipped`. So is a trail that declares a
`version` other than 1, the format this build writes; one with no `version`
reads as that format. The list stops after 200 trails in file name order and
then says `bounded`. A save under the name of a trail the list reads replaces
that trail and keeps its creation time. Any other save tries `<slug>.json`,
`<slug>-2.json`, … in turn and writes a new trail at the first that no entry in
the directory holds, unless it first meets a trail of its name that the list
did not reach (one past the 200), read as the list reads one: that trail it
replaces in the same way. An entry whose name is one of these once lowercased,
once uppercased and then lowercased, or once lowercased, uppercased and
lowercased again (`Tour.json`, `tour.JSON`, `ſ.json` for `s`, `ẞ.json` for
`ss`), holds that id as well: a new trail does not take it, and a save does not
replace such an entry. The three readings are chosen for APFS and NTFS, the
volumes macOS and Windows format by default: both ignore case, so there such a
name may be the entry `<id>.json` names, which a new trail saved at that id
would replace. A volume that compares names by other rules may take a name none
of the readings matches for `<id>.json`. If the trails directory exists but
cannot be listed, a save that is not under a listed trail's name is refused
before it writes anything. Saves and deletes in one viewer run one at a time,
each from the listing to its answer, so saves that arrive together under names
that slug alike each keep a trail of their own and a later one sees the file an
earlier one wrote. Two viewer processes saving into one project do not
coordinate: if both choose the same new id at once, the later rename replaces
the earlier trail. The viewer's save form judges from the trails in the list,
before the server answers, whether a save replaces one, so a save that will
replace a trail of its name past the 200 is offered as Save, with no warning
that it replaces a trail. The toast after a save follows the answer's
`replaced` and says Trail replaced or Trail saved. A hop is stored by what it is
(qualified name, kind, file) with its node id only as a fast path, and every hop
is re-resolved when the list is read: `ok`, `moved`, `ambiguous` (a labelled
best guess) or `missing`. `--read-only` refuses saving and deleting with HTTP
403 and still lists what is there.

## Boundary

By default the server binds `127.0.0.1` only;
[Serving to other machines](#serving-to-other-machines) covers `--host` and the
flags beside it. It refuses, before anything else is read:

- a method other than `GET`, `HEAD`, `POST`, `DELETE` (405);
- a `Host` that is not `localhost`, `127.0.0.1` or `[::1]` on its own port —
  the DNS-rebinding guard (403). Served to other machines it also answers the
  address it is bound to on its port and each `--allowed-host` on a port that
  entry takes;
- an `Origin` that is not the viewer's own (403): loopback on its port, or, when
  served further, the bound address on its port or an allowed host. No
  `Access-Control-*` header is ever sent;
- with a token, a request that does not carry it (401);
- a write without the `x-codegraph-ui: 1` header or with a non-JSON body type
  (403), a write outside `/api/` (405), or a body over 64 KB (400);
- a raw path with a `..` segment however it is encoded, a control byte, a
  backslash or a malformed escape (404).

Every file the API reads goes through one chokepoint that refuses an absolute
path, a traversal and a symlink that resolves outside the project, and only opens
files the index names. A path whose real location cannot be resolved for a
reason other than its absence, such as a file in a directory the viewer may list
but not search, is refused as well (403 `refused`), since a link in it could
lead anywhere: the refusal says that whether the path lies inside the project
could not be checked, with the error, and the endpoint shows nothing of the
file, not even the row the index keeps for it.
A request's path is percent-decoded once, where the
server reads it (a query value by the query parser), and the chokepoint takes
the path as given: a `%` in a file name is part of the name, so `a%20b.ts` and
`100%.ts` open as themselves. It refuses a path holding a control character,
DEL or a backslash, a name the index stored included. The project root goes
through the check the MCP tools use
([Sensitive folders](mcp.md#sensitive-folders)) when the viewer opens it and
again for every file it reads: a system folder itself, a credential or
configuration folder in the home directory or anything inside one, and on
Windows a UNC or device path are refused, whether the path names them directly,
through a link or in another spelling, with the MCP tools' words.
`codegraph ui` checks the folder it is given first, so a refused folder is
turned away before the viewer looks above it, then looks for an index at or
above the folder and checks the root it finds. The home directory and the
folders above it are served.
Every response carries `nosniff`, `Referrer-Policy: no-referrer` and a content
security policy that allows only the viewer's own scripts and connections. By
default the policy ends `frame-ancestors 'none'` and the response carries
`X-Frame-Options: DENY`; `--frame-ancestors` changes both.

## Serving to other machines

`codegraph ui` listens on `127.0.0.1` unless `--host` names another address.
These flags serve it to other machines; with none of them the viewer and its
output are the defaults above.

| Flag                           | Default   | What it does                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------ | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--host <ADDRESS>`             | 127.0.0.1 | The address to listen on: an IP literal (`::1` and `[::1]` both) or `localhost`; nothing is looked up, and an IPv4-mapped address such as `::ffff:0.0.0.0` is its IPv4 address. `0.0.0.0` or `::` listens on every interface and needs at least one `--allowed-host`; it then answers loopback names and the allowed hosts only, so an address clients use goes in an `--allowed-host` too. |
| `--allowed-host <HOST[:PORT]>` | none      | A host name or address clients reach the viewer by; repeat for more. No scheme, path or wildcard. Without a port the entry is answered on no port, 80, 443 and the viewer's port; with one, on that port only, and on no port when it is 80 or 443.                                                                                                                                         |
| `--frame-ancestors <SOURCE>`   | `'none'`  | Who may show the viewer in a frame; repeat for more: `'self'`, `'none'` (alone), `http(s)://host[:port]` or `https://*.domain`. Quote it so the shell keeps the quotes: `--frame-ancestors "'self'"`.                                                                                                                                                                                       |
| `--auth token\|none`           | see below | Whether requests need the viewer's token.                                                                                                                                                                                                                                                                                                                                                   |
| `--open`                       | off       | Open the browser at a URL that carries the token, too.                                                                                                                                                                                                                                                                                                                                      |

A value the viewer cannot read, `'none'` beside another frame source, or every
interface without an `--allowed-host` exits 1 with one sentence saying so,
before anything binds.

### Who needs the token

- `--auth token` asks for the token on any address.
- `--auth none` asks for none on any address, loopback included, and makes the
  viewer read-only: Save is replaced by "This viewer was started with --auth
  none, so trails cannot be saved.", and a refused save's hint says to restart
  without `--auth none` (and `--read-only`, when given). Every start prints to
  stderr
  `warning: --auth none serves <project> on <address>:<port> without a token, to anyone who can reach that address; the viewer is read-only.`
- Without `--auth`, the viewer asks for the token on any address that is not
  loopback, and on loopback too once an `--allowed-host` is given or
  `--frame-ancestors` is anything but `'none'`: that is the shape of a reverse
  proxy or of a page that embeds the viewer, which other machines reach. With
  none of those it asks for no token, as before.

A Host check stops a browser being pointed at the viewer under another name; it
does not stop a client that writes any `Host` it likes, which is why an address
other machines can reach needs the token.

### The token

The token is 32 random bytes written as 64 lower-case hex digits, drawn afresh
at every start. It appears only in the URLs the command prints on stdout and is
never logged. The banner lists one URL per way in: the bound address first,
unless it is every interface, then each allowed host. An entry without a port is
`http://<host>:<port>/`, one on 443 `https://<host>/`, one on 80
`http://<host>/` and one on another port P `http://<host>:P/`, each followed by
`?token=<hex>`.

- Opening the printed URL is a `GET` (or `HEAD`) of `/?token=<hex>`. The right
  token is answered `303 See Other` to `./` with
  `Set-Cookie: codegraph-ui-<port>=<hex>; HttpOnly; SameSite=Lax`; a wrong one
  is refused. The cookie has no `Path`, so it follows a proxy's sub-path, no
  `Max-Age`, so it ends with the browser session, and no `Secure` (below). A
  `?token=` on any other path, `/api/*` included, counts for nothing.
- Every other request carries the cookie, which the page's own requests and the
  live channel send by themselves, or `Authorization: Bearer <hex>`, for a
  script. That covers the bundle, `HEAD`, `/api/*` and `/api/events`. A request
  without either is answered `401` with `WWW-Authenticate: Bearer`: under
  `/api` as `{"error": …, "code": "unauthorized"}`, elsewhere as the text
  `Refused: this viewer needs its token. Open the URL codegraph ui printed, or send Authorization: Bearer <token>.`
  The comparison takes the same time
  wherever the two first differ.
- Writes still need the `x-codegraph-ui` header. A page on another site cannot
  send it without a CORS preflight, which the viewer never answers, so
  `SameSite=Lax` lets no cross-site write through.
- With the token the viewer opens no browser unless `--open` is given: the URL
  would be on the browser's command line, which other users of the machine can
  read (`/proc/<pid>/cmdline` on Linux). Without the token it opens one unless
  `--no-open` is given, as before.

### Plain HTTP, and what to put in front

The viewer speaks plain HTTP and has no TLS of its own. Off loopback the token,
the cookie and your source code cross the network in clear text, where anyone on
the way can read them and replay the token. Reach it through one of these:

- **An HTTPS reverse proxy.** Run the viewer on loopback with the proxy's public
  name, `codegraph ui --allowed-host viewer.example:443`, which prints
  `https://viewer.example/?token=…`. The entry is needed whether the proxy
  passes the client's `Host` or rewrites it (nginx's default
  `proxy_set_header Host $proxy_host` sends `127.0.0.1:<port>`): the browser's
  `Origin` is still `https://viewer.example`.
- **An SSH tunnel.** On the remote machine run `codegraph ui --port 4747`, and
  on yours `ssh -L 4747:127.0.0.1:4747 <host>`, then open the printed
  `http://127.0.0.1:4747`. The local port must be the viewer's port, because the
  Host check compares ports; a tunnel on another local port needs
  `--allowed-host localhost:<local port>`, which turns the token on.
- **A VPN**, with `--host` set to the viewer's address on it or `0.0.0.0`, and
  `--allowed-host` set to the name or address clients use.

### Limits

- The cookie is `SameSite=Lax` and has no `Secure` attribute. Behind an HTTPS
  proxy the browser also sends it on plain-HTTP requests to that host name.
  Cookies do not tell ports apart either, so a server on another port of the
  same host name can read it; the port in its name only keeps two viewers'
  cookies apart. A cross-site frame does not get the cookie, so a page that
  embeds a viewer with a token must be on the same site as the viewer.
- `::` behaves differently by platform: Linux and macOS usually take IPv4
  connections on it as well (unless Linux's `net.ipv6.bindv6only` is set),
  Windows takes IPv6 only. Use `0.0.0.0` for IPv4.
- Listening off loopback can bring up the Windows Defender Firewall prompt or
  the macOS application firewall's.
- Every client's saved trails are signed with the same name: git's `user.name`
  in the project, else the account the viewer runs as.
- The server sets no time limit on reading a request's headers, and the live
  channel has no limit on subscribers: anyone who can reach the viewer can hold
  connections open.

## Links from MCP answers

An MCP server can link the symbols of its answers to a viewer of the same
project. Set `CODEGRAPH_UI_BASE_URL` in the MCP server's environment to the
address the viewer's printed URL starts with, without its `?token=…`:
`http://127.0.0.1:4747/` on this machine, `https://viewer.example/` behind a
proxy, with the proxy's sub-path when it has one. An answer about the server's
default project then ends a search result's title, a callers or callees
entry, a node section's title and a multi-definition list line with
` · view: <address>#/s/<id>?hl=<line>`, which opens that symbol's page and
highlights its line. Impact entries, symbol maps, explore answers and answers
about another project link nothing
([MCP reference](mcp.md#node-ids-and-viewer-links)).

- The address is the MCP server's setting. The viewer does not read it, and
  nothing checks that a viewer listens there or shows the same project. Without
  `--port` the viewer may take another port than last time (4747 or the next
  free one), so start it with `--port` to keep the address.
- A link carries no token. A viewer that asks for one
  ([Who needs the token](#who-needs-the-token)) answers a link with `401` until
  the browser holds its cookie: open the URL the viewer printed in that browser
  first. The cookie is `SameSite=Lax`, so the browser sends it with a link
  followed from another site, an agent's chat page for one, which opens as a
  top-level page. It lasts until the browser session ends; a restarted viewer
  draws a new token, and its printed URL has to be opened again.

## Live updates

`GET /api/events` is a server-sent event stream: `hello` (the index revision the
client is synchronised against, and which observers came up), `changed` (source
files that changed on disk, root-relative logical paths, at most 200 named with
the real total; `scan: true` when the change could not be described file by
file), `index` (another process finished writing the graph, with the files it
re-indexed) and `degraded` (live watching stopped for good). A comment frame
every 25 seconds keeps the connection alive; nothing polls.

The source half is the engine's own watcher in observe-only mode
(`WatchOptions::observe_only`): the same per-platform registration, indexing
scope, symlink mapping, debounce and degrade latch as `serve`'s watcher, with
its two sync closures replaced by reporters — it never writes the index.
`CODEGRAPH_NO_WATCH`, `watch.enabled = false` and a root no index may be built
in (such as `$HOME` or a folder above it;
[`cli.md`](cli.md#folders-init-index-and-sync-refuse)) turn it off, and `hello`
says so. The index half is one non-recursive watch on the index
directory: a settled write (400 ms of quiet, at most 3 s) is followed by one
revision query, and only a revision that moved becomes an event. An open or a
read there is not a write and wakes nothing, the viewer's own requests and
revision queries included (inotify reports every open). Both exist only
while a browser is subscribed.

The index half starts first. On macOS both halves take FSEvents stream roots
from one budget per process (see [Live file watch](cli.md#live-file-watch)),
and a source tree with many followed links outside the project could
otherwise spend it before the index directory had its root. A failed watch of
the index directory is logged on stderr. So are, as `serve` logs them, a project
watch config the source half cannot load, a source watcher that fails to start
(`file watcher failed to start`, as when the backend refuses the watch of the
project root), and the running source watcher's warnings, such as a linked
directory it could not watch; `hello` says which half came up.

A file that changed since it was indexed is **drifted**: size and millisecond
mtime first, then a sha256 when those disagree, so a rewrite of identical bytes
is not drift. Source is then omitted rather than sliced at line numbers that no
longer match (`/api/source?ondrift=current` serves the current bytes, flagged).
A file the index names that is no longer on disk, or that cannot be read (its
mode denies it, or it grew past 8 MB after its size was checked), is answered
with `drift: true`, `showing: "none"` and a reason saying so, with
`ondrift=current` too, since there are no bytes to serve; a file over 8 MB when
its size is checked is a `bad-request`.

## API

All answers are JSON; failures are `{error, code, hint?}` with `bad-request`
(400), `refused` (403), `not-found` (404), `no-index` / `index-unusable` (503) or
`internal` (500). Parameters are validated, never clamped.

| Route                                                         | Answers                                                                                       |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `GET /api`                                                    | the endpoints this server answers                                                             |
| `GET /api/stats`                                              | index state, graph counts, detected frameworks, thresholds, blast-radius scale                |
| `GET /api/search?q=&limit=`                                   | ranked symbol search with the `kind:` / `lang:` / `path:` / `name:` filters                   |
| `GET /api/node/<id>`                                          | one symbol: callers, callees, types used, members, type hierarchy, tests, outside refs, blast |
| `GET /api/nodes?id=…`                                         | names and locations for up to 60 ids, in the order asked                                      |
| `GET /api/source?file=&from=&to=&ondrift=`                    | verbatim lines with syntax classes, or a drift answer (also for a file it cannot read)        |
| `GET /api/file/<path>`                                        | a file's outline, imports in and out, dependencies, unresolved imports                        |
| `GET /api/filecode/<path>`                                    | a file line by line: call sites per calling symbol, references that leave the index           |
| `GET /api/routes?limit=`                                      | URL → handler map, when at least three production routes exist                                |
| `GET /api/entrypoints?limit=&routes=`                         | routes, files that run something at their top level, the widest-reaching tests, hubs          |
| `GET /api/map?root=&depth=`                                   | the repository by module: links with their declared subset, circular imports between files    |
| `GET /api/deadcode?limit=&kinds=&exported=&tests=&generated=` | what nothing reaches, grouped by file, with every exclusion counted                           |
| `GET /api/flow?from=&to=` · `?symbols=` · `?hop=…`            | the call path as cards with each hop's condition, and where the static graph stops and why    |
| `GET /api/screens`                                            | screens and the ways between them, each with the conditions it runs under                     |
| `GET /api/steps?anchor=&symbol=&depth=&limit=&through=`       | what happens from a screen, an endpoint or a symbol, as typed steps and in the code's order   |
| `GET /api/events`                                             | the live channel above                                                                        |
| `GET/POST /api/trails`, `DELETE /api/trails/<id>`             | saved trails, re-resolved; the one write                                                      |

`/api/source` classifies the lines with the extractor's own grammars. A Vue,
Svelte or Astro file is classified through its `<script>` elements, found as
the extractors find them but in any case, each with the grammar its `lang`
attribute names: `lang="ts"` or `lang="typescript"` TypeScript, a Vue
`lang="tsx"` TSX, anything else JavaScript, the attribute read as written, so
`LANG="TS"` is JavaScript. For Vue and Svelte that is the grammar the
extractor read the block with; an Astro `<script>` without `lang="ts"` is
highlighted as JavaScript though the extractor reads it as TypeScript, as
upstream's viewer does. A self-closing `<script … />` has no body and
covers nothing, and a block also ends at `</script >`. Astro's frontmatter is
TypeScript, and the markup stays unclassified.

A call's conditions (`when`) are read from the caller's current source with the
extractor's grammars, never stored. The Symbol view's caller and callee rows
carry them, a Flow hop carries them on its edge and in its label
(`calls · when !busy && ready`), and every Screens and Steps site carries the
conditions it runs under. A file that changed since it was indexed gives none,
and so does a language without condition rules: the rules cover TypeScript,
JavaScript, Swift, Python, Java, Kotlin, C#, Go, C, C++ and Objective-C. A
Symbol request reads at most 24 files and 400 sites, the focal file first, and
starts no new file after 40 ms.

Screens draws an app as its user meets it. A screen is a route whose name starts
with `/` (a Nuxt `server/api/` file is not one), and a way between two screens is
a `navigates` edge a router resolver drew, filed on the screens whose code
reaches it: from the code that navigates, the walk climbs back through calls,
renders, function references and containing components to the component a
route renders, or a layout the route renders inside, and never across a hop
into another execution context (a cross-tier channel, a native event). The
chain becomes the way's `via` and its call sites' conditions its `when`. A
layout's ways are drawn on every screen inside it, a component three or more
screens render is drawn once as shared chrome, and a navigation no screen
reaches is drawn from the function that holds it. With no screen route, or no
navigation into one, the answer is `routed: false`.

Steps walks forward from its anchor, a node id (`anchor`) or a name (`symbol`):
of several symbols with the name it takes a route, then a component, a
function, a method, a class, a constant and a variable, and lists up to eight
others as `ambiguous`. What it meets is typed: another screen; a handler, with
what fires it (a prop, a template binding, a decorator, a request, a queue
consumer); a call or an event that crosses a language, a tier or a channel
(`bridge`, `event`); a store action; and a call that leaves the index (`effect`:
the network, the database, a reply with its status, a queue, email, storage and
the rest). Plain calls fold into the link between two steps, listed as its
`via`. `depth` (1 to 14, 8 by default) is how many steps it walks, `limit` (20 to
400, 120 by default) how many it draws, and `through=1` enters the screens and
endpoints it reaches instead of drawing them as boundaries; `/api` lists the
first four, as upstream does. A helper with forty or more incoming edges and a
component five or more others render (a file rendering at its top level is no
parent) are dead ends, counted in `truncated`, and a walk from production code
never enters a test file. `program` is the anchor's body in the code's order,
with its forks, loops and early ends, for the _in order_ reading, or `null`
when the anchor has no body. A request without an anchor, or with a `depth` or
`limit` out of range, is a `bad-request`; an id or a name the index does not
hold is `not-found`.

The entry points' hubs leave out symbols in test files and in generated files
(the indexed flag or the path convention), so a vendored bundle's one-letter
functions, depended on by the bundle alone, never top the list.

The files that run something do not count the calls inside a Swift file's
top-level `#Preview { … }` macros, trailing closures included: a preview is
Xcode's canvas, so a view whose only top-level calls are previews leaves the
list, and a file with other top-level calls is ranked on those.

A directed Flow (`from` and `to`) looks its two ends up by the names as
written, a symbol's own name: a two-letter method, a Ruby `valid?` or `save!` and
an Objective-C selector such as `initWithFrame:` are found as any other name. A
`symbols` Flow takes the names of its query as explore's Flow does, in any
script, and keeps every route to a symbol that no other route beats: one that
gets there in no more hops, through as many named symbols, ending on no more
unnamed ones. A longer route through a named symbol is kept beside a shorter
one through an unnamed symbol, so the Flow can still pass the named one; of two
routes of one length the one through more of the named symbols wins, not the
one the index lists first; and no route passes a symbol twice.

The routes list, and the routes among the entry points, hold one row per
route: the handler a resolver bound to it (a screen's component, such as a Nuxt
page's own, counts, upstream #2267), else `inline handler` standing for a
handler written at the registration, which opens on the route itself and offers
no Flow. A symbol's members list each member once, never the symbol itself or a
file.

The routes list's `limit` counts routes. It reads a window of four routes for
each one it shows, plus one, in file and line order with the node id breaking
a tie, and every row of each, so an inline handler with dozens of calls takes
one place. A route is dropped once it is read when its handler is in a test or
example file, under a `__test__/` folder or in a generated file, or when its
inline handler is written in a test or example file. Tests and examples are
the engine's wide reading of a path, the one explore ranks with: any
ecosystem's test file names and folders, and the `examples/`, `samples/`,
`fixtures/`, `benchmarks/`, `demos/` and `integration/` folders above a path's
first `src/`. A dropped route still takes a place in
the window, so a full window that is mostly such routes lists fewer than
`limit` routes, or none, and says `truncated`; with fewer than three
production rows left in it, the answer is `routed: false` instead. `truncated`
says the list may have been cut: more than `limit` routes remained after the
drop, or the window came back full, its dropped routes counted, and the routes
past it went unread, whether or not they would have been dropped. So a full
window says `truncated` even when every route the list could show is shown.
Entry points then gives as its total the index's route count, which also
counts the routes the list drops, and at least one more than it shows.

The detected frameworks, in `/api/stats` and the entry points, come from the
project's manifests, such as `package.json`, read under the project's
`indexing.max_file_size`, the limit the index was built under.

The Map, asked for no `root`, opens on the top directory holding a clear
majority of the non-test symbols, files loose in the repository root counted in
the whole. When that directory draws one box at every depth (Express's `lib/`,
an R package's `R/`) and the whole repository draws more, it opens on the whole
repository instead. A folder with exactly one subfolder and no file of its own,
read from every indexed file with tests included, is not a level: a Maven or
Gradle project's `src/main/java/com/acme/app/` counts as one, so the map opens
on the packages under it. A box's `label` writes such a chain of three or more
folders `first/…/last` (`src/main/…/app/owner`); the `id`, the box's tooltip
and the side panel keep the whole path, and every other label is the id.

The Map's circular imports read `imports` edges alone, as
[`codegraph cycles`](cli.md#codegraph-cycles--circular-imports-between-files)
does. On the whole repository they are the groups `cycles` reports. Under a
narrower root the Map finds the groups again among the imports whose two files
are both under that root, so a group that runs through a file outside the root
keeps only the files that still import each other in a circle inside it, and
can shrink, split or drop out. Two pages that link to each other are not a
circular import, nor is an interface call that reaches a test's fake. A box's
dependent counts still read every cross-file edge kind at or above the
confidence floor.

The Dead code list leaves off a symbol carrying a decorator, including one
imported from outside the index (`@HostListener`, `@Cron`), which leaves only
the resolver's unresolved `decorates` row. It also leaves off a TypeScript hook
its framework calls by name, counted as `hooks`: a method on a decorated class
that skips the `implements` clause (`ngOnInit` without `implements OnInit`),
when the classes that do write an interface from outside the index out, more
than half of them decorated, all have the method, declared or inherited, and at
least two and more than half of them declare it. Which names are hooks comes
from those classes, not from a list, so an unused helper on the same component
stays listed. Java, C# and Kotlin check the interface itself, so the rule is
TypeScript's only.

## Differences from upstream

The wire shapes, limits, error codes and refusals follow upstream `v1.6.1`, and
those of Steps, Screens and the conditions follow upstream `e8ddc4e2`. Where the
Rust graph holds different facts, the viewer shows what this index holds:

- Steps reads the name a call was written with (`prisma.user.create`, where the
  edge says `create`) from the reference that resolved at the call's site.
  Upstream keeps it on the `calls` edge (`metadata.refName`); this index keeps it
  on the resolved reference, and the edge carries no copy. Of several names
  resolved at one site the walk takes the one whose last segment is the target's
  name; with none, or more than one, the target's name stands in, as upstream's
  does for an edge without `refName`.
- Screens and Steps visit the graph in a total order: edges by line and target,
  then kind and column; a layer of callers target by target, each target's
  edges by source, line, column and kind; names by the locale collation, then
  bytes. A fresh index and a synced one draw the same picture. Upstream takes
  the store's row order, so where two equally long ways reach one step, the one
  drawn can differ from upstream's.
- Each screen a navigation is filed on gets a site of its own, with that
  screen's chain of conditions. Upstream reuses one site object for every
  screen and rewrites its `when` for each, so its second screen repeats the
  chain's conditions and every link holding the site shows the last value.
- A component wrapped where it is declared (`memo(Capture)`,
  `styled(Button)`) has no edge from the wrapper to what it wraps, upstream's
  `wrapped` edge, and the reference to the wrapped component is made by the
  file. A navigation inside it is filed on the screen of the file that holds
  it, with an empty `via`, rather than through the wrapper.
- The Symbol view's conditions keep upstream's 40 ms budget: past the focal
  file, how many files are read depends on the machine, so a row from another
  file can come back without its condition.
- Routes come from the framework resolvers of this port's registry that make
  route nodes: the client routers and file-route frameworks (React Router,
  TanStack Router, Vue Router, Angular Router, Next.js, Nuxt, SvelteKit,
  Astro and Expo Router) and the server frameworks (Laravel, Drupal,
  Express, NestJS, Django, Flask, FastAPI, Rails, Spring, Play, Go, GoFrame,
  Rust's axum and actix, ASP.NET and Vapor).
- The Rust index synthesizes the edges of the passes the
  [architecture's synthesis section](architecture.md#synthesis) lists, the
  cross-tier HTTP client, queue job, event bus and test request edges among
  them, so a flow shows a dashed `via …` hop for those and for no other
  upstream synthesis pass
  ([KNOWN_DIFFS](upstream-sync/KNOWN_DIFFS.md#deferred-colby-resolution-behavior-task-20-codegraph-resolve)
  lists the ported ones). A Go interface's implicit implementations are
  in its type hierarchy, marked synthesized (`go-implements`).
- An unresolved import is recorded by the binding it names, not by the module
  specifier, and the File view lists it that way.
- The bundle is embedded in the binary, so upstream's `CODEGRAPH_VIEWER_PATH`
  has no counterpart.
- An exported Map writes each box's label, the text the canvas draws and sized
  the box for. Upstream's export writes the id, cut to fit, so a Maven package
  reads `src/main/java/com/ac…` in the image.
- A Steps picture of 24 boxes or fewer is drawn whole: beside the open key when
  it fits there at a zoom of 0.2 or more, else on the whole canvas, at a zoom of
  no less than 0.2 either way; one too wide even for that is centred. Upstream
  (`e8ddc4e2`, the same code at its main `461a5d87`) keeps the key's room at a
  0.4 floor, so a wide row of effects runs off the canvas's right edge, and a
  canvas narrower than the key's room pushes the whole picture off it.
- The Steps and Screens keys never run past their canvas: the rows scroll under
  the key's button. Upstream's keys have no height limit, so on a canvas shorter
  than the Steps key the top of the key is cut off, with the button that closes
  it.
- The Symbol view's two rails write each condition in full, wrapping a long one:
  a Calls row grows a line per condition, and a Called by condition wraps inside
  its card. Upstream cuts a condition at the row's right edge, with no ellipsis,
  and its Calls row prints the whole file path before it.
- The read chokepoint refuses a path with a backslash on every platform;
  upstream (`2afee00c`) refuses one on Windows only. A name the index stored
  never holds one.
- A new saved trail takes an id that no entry in the trails directory holds,
  an entry the list skips included (another `version`, a file that does not
  parse, a link, a name that one of the
  [three case readings](#what-it-reads-and-what-it-writes) makes `<id>.json`).
  Upstream's save (`a565f215`) avoids only the ids of the trails it lists, so a
  new trail whose name slugs the same writes over such a file.
- A save under the name of a trail past the 200 the list reads, met at one of
  the ids the save tries, replaces that trail and keeps its creation time.
  Upstream does not see that trail: its save writes a new one, over that trail
  when it holds the slug.
- A save into a trails directory that exists but cannot be listed is refused.
  Upstream reads such a directory as empty and saves, over a trail of another
  name when one holds the slug.
- Saves and deletes in one viewer run one at a time, so saves that arrive
  together under names that slug alike each keep a trail. Upstream's save
  (`v1.6.4`) takes no lock: two that choose the same new id keep only the
  trail renamed last, and both answer that they saved.
- `/api/source` answers a file the index names but cannot read with
  `showing: "none"` and a reason. Upstream (`v1.6.4`) answers a failed read as
  `internal` (500).
- A path whose real location cannot be resolved for a reason other than its
  absence is refused saying that its place could not be checked. Upstream's
  `validatePathWithinRoot` (`v1.6.4`) refuses it as a path outside the
  project.
- The routes list counts its window before it drops test and generated
  handlers, so a full window says `truncated` whatever it dropped, unless
  fewer than three production rows are left in it, which answers
  `routed: false`. Upstream (`33dc2ae7`) counts the routes left after the
  drop, so a full window that dropped some reads as not full, and the list can
  read as whole while routes past it went unread. Where every route past it
  would have been dropped too, upstream's list rightly reads as whole and this
  one says `truncated`. The window breaks a tie of file and line by node id,
  where upstream leaves the order of such routes to SQLite.
- The viewer runs without a setting. Upstream still gates it: its
  `src/bin/viewer-gate.ts` (last changed in `2c4d4eb9`) refuses `ui`, `web`,
  `help ui` and `ui --help` before any startup work unless `CODEGRAPH_UI=1` is
  set, and leaves the command out of `--help`. This port has no gate and
  ignores `CODEGRAPH_UI`.
- `--host`, `--allowed-host`, `--frame-ancestors`, `--auth` and `--open` have
  no upstream counterpart. Upstream binds `127.0.0.1` only, and its
  `src/ui-server/constants.ts` (last changed in `0196c2e5`) says of
  `LOOPBACK_ADDRESS`: "The only interface the server ever binds. Not
  configurable, on purpose: this process serves the user's source code, and a
  `--host` flag is one typo away from publishing it to the local network." The
  default here is the same, and
  an address other machines can reach needs the token unless `--auth none`
  says otherwise, which makes the viewer read-only.
- The project-root check is the one every entry point shares, and it refuses
  more than upstream's `validateProjectPath` (`v1.6.4`): `.kube`, `.docker`,
  `%SystemRoot%`, a credential folder reached through a bind mount, which only
  its physical identity gives away, and on Windows every UNC and device path.
  On Linux it does not ignore case, so `/ETC` is not `/etc`; upstream
  lower-cases the path on every platform.
  [KNOWN_DIFFS](upstream-sync/KNOWN_DIFFS.md#project-roots) lists these with
  the other entry points.

## Look and themes

The viewer is drawn in direction D of [`design/viewer-d.md`](design/viewer-d.md):
an icon nav rail on the left, a command bar with the `⌘K` / `Ctrl+K` search
palette, the trail ribbon under it while a trail exists, and each view as
rounded islands 8 px apart. Below 1024 px wide the rail narrows, the Symbol
view's Called by rail becomes a drawer behind a header button, and the Steps and
Screens keys start closed whatever the reader last chose; below 600 px a bottom
tab bar (Start, Map, Symbol, Flow, More) replaces the rail, the Symbol view
shows one pane at a time (Code, Called by, Calls), and tapping a call in the
code opens a sheet with that line's calls. At any width an open Steps or Screens
key stays inside its canvas: its rows scroll under the button that closes it.
Those two keys store their open or closed state only when the reader opens or
closes one, so a narrow screen's closed start never changes the desktop's.

There are two themes with the same token names: **Nebula** (dark, §3.1 of the
spec) and **Daylight** (light, §3.6). The viewer follows the operating system's
`prefers-color-scheme` until the reader picks one: the theme control — System,
Dark, Light — sits in the nav rail's foot on desktop and tablet and in the More
sheet on the phone. The choice is stored in the browser's `localStorage` under
`codegraph-ui.theme` and applied as `data-theme` on the page; System removes
it. Copy image and Download SVG on the Flow and Map views paint the theme on
screen. `ui/tests/theme-contrast.test.ts` reads both token sets out of
`ui/src/lib/theme.css` and fails if any pair the spec declares falls below
4.5:1.

Interface text is set in Inter, code and names in JetBrains Mono, both bundled
(OFL) so the viewer never fetches a font; ligatures are off, so `->` reads as
written. The icons are Lucide (ISC) geometry, copied into
`ui/src/lib/icons.ts` with its notice.

### Direction D as built — 偏离（画板 vs 落地，供 owner 复核）

| item                     | board                                          | landed                                                                                                                                                                                     |
| ------------------------ | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| project switch           | name, chevron and a `main · <sha>` branch pill | the name alone: one project per viewer, and the API carries no git branch                                                                                                                  |
| rail foot                | keyboard and settings                          | the theme switch above them; keyboard opens the shortcut sheet, settings a panel of what this viewer reads (port, read-only and watching are command-line choices)                         |
| Saved trails destination | a trails screen                                | opens Entry points, which lists saved trails first                                                                                                                                         |
| Start, entry card        | "Entry functions" with Flow buttons            | "Where it starts" — routes when the project is routed, else the files that run something at their top level — opening the row; a flow starts from Entry points                             |
| Flow                     | 190 × 168 step cards and a step-detail panel   | upstream's cards opened at each call window, restyled; Every hop table below; its Runs when column reads each hop's condition, "—" for a call that always runs                             |
| Map toolbar              | zoom readout and an Include tests switch       | the zoom controls; Include tests lives in the inspector's View section; Open crate is Open first file                                                                                      |
| Map key                  | the one-line legend                            | the same, opening to upstream's full key on request (upstream opened the full key by default)                                                                                              |
| File, This file          | edges in and out, prod and test files          | how many files depend on it and it on them, its symbols, its size — no edge totals in the payload                                                                                          |
| hierarchy                | a supertrait outside the index drawn at 50 %   | not drawn: the payload carries no outside-index supertypes                                                                                                                                 |
| code lines               | a long line ends in `…`                        | a long line scrolls sideways, as upstream's did                                                                                                                                            |
| trail hops               | qualified names                                | the symbol's name, as upstream labels a hop                                                                                                                                                |
| SVG export               | — (upstream: always light)                     | the theme on screen                                                                                                                                                                        |
| ligatures                | the boards show `->` as an arrow               | off (§13 left it open; source fidelity decides)                                                                                                                                            |
| tablet Symbol            | blast radius as two stat tiles under the code  | the four tiles stay at the foot of the Called by drawer                                                                                                                                    |
| Screens (D-08)           | cyan focus path, the rest dimmed, amber band   | upstream's canvas in D's colours: thin route frames, dashed origins on top, grey ways lit when a screen is selected; the key opens over the lower left, and below 1024 px it starts closed |
| Steps (D-09)             | amber fork chip, green/red arms, step list     | upstream's canvas in D's colours: a framed decision box with neutral yes/no pills, dashed boxes for calls leaving the index; the key opens on the left, and below 1024 px it starts closed |

Layout constants the components measure against moved with the design; the
suites pin them by name: hierarchy rows 24 → 26 and indent 22 → 28; file
outline rows at a 30 px pitch; map nodes 40 → 52 high, layers 74 → 44 and boxes
34 → 28 apart; callee rows 34 → 44 high with a 52 px pitch, except that a row
that carries conditions grows a line for each, and the next row keeps 8 px under
it (D-02 draws every row 44 high). Character advances
were re-measured in Chrome against the bundled fonts: the map label (12 px
JetBrains Mono 500) 7.81 → 7.2, the map meta line (11 px Inter) 5.9 → 5.5, the
flow link label (11 px mono) 6.65 → 6.6, the Screens pill (10.5 px mono) 6.3,
unchanged.

## Developing the frontend

The frontend lives in `ui/` with its own pinned dependencies and a committed
`ui/package-lock.json`; `npm ci` is the only install path. `npm run build` (or
`make ui`, which runs `npm ci` first) writes
the production bundle into `crates/codegraph-ui/viewer/`, which the crate's
`build.rs` embeds at compile time, so `cargo build` and `cargo install --git`
never need Node. The bundle is committed, and `make ui-check` (the CI `UI` job)
runs `npm ci`, `svelte-check`, the vitest suites and a fresh build, then fails if
the committed bundle is not byte-for-byte that build. `make pre-ci` includes it.

The Rust side is tested against indexed fixture projects in
`crates/codegraph-ui/tests/` (each file a port of the upstream suite it is named
after) and the CLI in `crates/codegraph-cli/tests/cli_ui.rs`; the frontend's
own suites are in `ui/tests/`.
