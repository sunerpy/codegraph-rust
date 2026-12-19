#!/usr/bin/env python3
"""PR-GO1 frozen A/B: the three candidate source edits of a Go corpus's
benchmark directory (the task's list), each an `old -> new` replacement of
one occurrence, for ws_sync.py edit:<path>. What a package-level value and a
method are is read from the candidate's fresh index of the same tree
(<candidate db>, opened with immutable=1): its Go nodes and the go_heads
lane's rows (project_metadata `go_heads:<path>`, one entry per type and per
package-level var or const, with every name its text mentions).

  pkgvar   in the file declaring the type that the most package-level values
           mention (a value entry of the head rows mentions the type's name:
           in the type's own package, or in another package of the module
           whose entry imports the type's package), one package-level var
           changes its type: the first var of the file (by line) whose entry
           mentions that type, else the file's first var (a blank `_` var,
           through which no call goes, is never the one changed; it still
           counts as a value mentioning a type); its written type
           (or, with none written, the place after its name) becomes `*M`,
           M the struct of the file's package with the most methods other
           than the type the var is written with (interfaces and aliases
           are written without `*`); a type whose file holds no var is
           passed over for the next one
  newmeth  the module package that the most Go files import (import lines
           read from the text; the import path is the module path, plus
           `/<dir>` for a package below the root) gains, at the end of the
           file declaring its struct with the most methods, a method
           `func (x *T) N() {}` whose name N is the member name the most
           parked Go calls (unresolved_refs, kind calls, `recv.N`) are
           written with among those T does not declare (the method-set
           retry of review round 1, R2/R6, reads every parked call of N)
  bigfn    the largest .go file (bytes; ties by path in byte order) gains a
           one-line function at its end

Every target file is an indexed Go file; ties are broken by path in byte
order, then by name. The end of a file is located by its shortest run of
last lines that occurs once in the file.
Output: a JSON file {"edits": {tag: {...}}, "ranking": ...}.
usage: pick_goedits.py <benchmark dir> <candidate db> <module path> <out json> [tags]
"""

import collections
import hashlib
import json
import os
import re
import sqlite3
import sys

TYPE_KINDS = ("struct", "interface", "type_alias")
NEW_FUNCTION = "func codegraphABProbe() int { return 0 }\n"
IMPORT_ONE = re.compile(r'^\s*import\s+(?:[A-Za-z_]\w*\s+|\.\s+|_\s+)?"([^"]+)"')
IMPORT_ITEM = re.compile(r'^\s*(?:[A-Za-z_]\w*\s+|\.\s+|_\s+)?"([^"]+)"')
IDENT = re.compile(r"^[A-Za-z_]\w*$")
SPEC_TYPED = re.compile(r"^(?P<pre>\s*(?:var\s+)?)(?P<names>[A-Za-z_]\w*(?:\s*,\s*[A-Za-z_]\w*)*)(?P<sp>\s+)"
                        r"(?P<type>[^=\s/][^=]*?)(?P<rest>\s*(?:=.*)?)$")
SPEC_UNTYPED = re.compile(r"^(?P<pre>\s*(?:var\s+)?)(?P<names>[A-Za-z_]\w*(?:\s*,\s*[A-Za-z_]\w*)*)(?P<rest>\s*=.*)$")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def bkey(s):
    return s.encode("utf-8")


def pkg_of(path):
    d = os.path.dirname(path)
    return d if d else "."


def unique_tail(text):
    lines = text.split("\n")
    for k in range(1, len(lines) + 1):
        tail = "\n".join(lines[-k:])
        if tail.strip() and text.count(tail) == 1:
            return tail
    raise SystemExit("no unique tail")


def unique_line(text, index):
    """The source line at index (0-based) with its newline, widened upward
    by whole lines until it occurs once; returns (old, offset of the line in
    old)."""
    lines = text.split("\n")
    for k in range(0, index + 1):
        chunk = "\n".join(lines[index - k:index + 1]) + "\n"
        if text.count(chunk) == 1:
            return chunk, len("\n".join(lines[index - k:index])) + (1 if k else 0)
    raise SystemExit(f"line {index + 1} never unique")


def base_type(written):
    w = written.split("//")[0].strip()
    w = re.sub(r"^[\*\[\]0-9\s]*", "", w)
    w = w.split("[")[0]
    return w.rsplit(".", 1)[-1].strip()


def main():
    root, db, module, out = sys.argv[1:5]
    tags = sys.argv[5].split(",") if len(sys.argv) > 5 else ["pkgvar", "newmeth", "bigfn"]
    con = sqlite3.connect(f"file:{db}?immutable=1", uri=True)
    go_files = sorted((p for (p,) in con.execute("SELECT path FROM files WHERE language = 'go'")), key=bkey)
    nodes = con.execute("SELECT kind, name, qualified_name, file_path, start_line FROM nodes WHERE language = 'go'").fetchall()
    rows = {k[len("go_heads:"):]: json.loads(v) for k, v in
            con.execute("SELECT key, value FROM project_metadata WHERE key LIKE 'go_heads:%'")}
    parked = collections.Counter()
    for (name,) in con.execute("SELECT reference_name FROM unresolved_refs WHERE language = 'go' AND reference_kind = 'calls'"):
        if "." in name:
            tail = name.rsplit(".", 1)[1]
            if IDENT.match(tail):
                parked[tail] += 1
    con.close()
    indexed = set(go_files)
    texts = {p: open(os.path.join(root, p), "rb").read() for p in go_files}

    types = collections.defaultdict(list)          # (pkg, name) -> [(file, line, kind)]
    values = collections.defaultdict(list)         # file -> [(line, name, kind)]
    methods = collections.defaultdict(set)         # (pkg, type) -> {method}
    for kind, name, qname, fp, line in nodes:
        if kind in TYPE_KINDS:
            types[(pkg_of(fp), name)].append((fp, line, kind))
        elif kind in ("variable", "constant"):
            values[fp].append((line, name, kind))
        elif kind == "method" and "::" in (qname or ""):
            owner = qname.rsplit("::", 1)[0].rsplit("::", 1)[-1].rsplit(".", 1)[-1]
            methods[(pkg_of(fp), owner)].add(name)
    for k in types:
        types[k].sort(key=lambda t: (t[0].endswith("_test.go"), bkey(t[0]), t[1]))

    def generic(t):
        fp, line, _kind = types[t][0]
        lines = texts[fp].decode("utf-8", "replace").split("\n")
        src = lines[line - 1] if 0 < line <= len(lines) else ""
        return re.search(r"\b" + re.escape(t[1]) + r"\s*\[", src) is not None

    def structs_by_methods(pkg, skip=()):
        cands = [t for t in types if t[0] == pkg and types[t][0][2] == "struct" and t[1] not in skip and not generic(t)]
        return sorted(cands, key=lambda t: (-len(methods.get(t, ())), t[1]))

    edits, ranking = {}, {}
    for tag in tags:
        if tag == "pkgvar":
            counts = collections.Counter()
            for fp, row in rows.items():
                p = pkg_of(fp)
                vnames = {n for _l, n, _k in values.get(fp, [])}
                for e in row["entries"]:
                    if e["name"] not in vnames:
                        continue
                    seen = set()
                    for m in e["mentions"]:
                        if (p, m) in types:
                            seen.add((p, m))
                    for imp in e.get("imports", []):
                        q, path = imp.split("=", 1)
                        if path == module or path.startswith(module + "/"):
                            d = path[len(module):].lstrip("/") or "."
                            for m in e["mentions"]:
                                if (d, m) in types and (p, m) not in types:
                                    seen.add((d, m))
                    for k in seen:
                        counts[k] += 1
            ranked = sorted(counts, key=lambda t: (-counts[t], bkey(t[0]), t[1]))
            pick = None
            for t in ranked:
                fp = types[t][0][0]
                if fp not in indexed:
                    continue
                vars_ = sorted((v for v in values.get(fp, []) if v[2] == "variable" and v[1] != "_"), key=lambda v: v[0])
                if not vars_:
                    continue
                entries = {e["name"]: e for e in rows.get(fp, {"entries": []})["entries"]}
                mention = [v for v in vars_ if t[1] in (entries.get(v[1]) or {}).get("mentions", [])]
                pick = (t, fp, (mention or vars_)[0], bool(mention))
                break
            if pick is None:
                raise SystemExit("pkgvar: no type whose file holds a package-level var")
            t, fp, (line, vname, _k), mentions_t = pick
            data = texts[fp]
            text = data.decode("utf-8", "surrogateescape")
            lines = text.split("\n")
            src = lines[line - 1]
            body, comment = (src.split("//", 1)[0], "//" + src.split("//", 1)[1]) if "//" in src else (src, "")
            m = SPEC_TYPED.match(body.rstrip())
            written = None
            if m and vname in [n.strip() for n in m.group("names").split(",")] and not m.group("type").startswith("="):
                written = m.group("type").strip()
            else:
                m = SPEC_UNTYPED.match(body.rstrip())
                assert m and vname in [n.strip() for n in m.group("names").split(",")], (fp, line, src)
            current = base_type(written) if written else None
            targets = structs_by_methods(pkg_of(fp), skip={current} if current else ())
            if not targets:
                raise SystemExit(f"pkgvar: no struct in {pkg_of(fp)}")
            mt = targets[0]
            new_type = ("*" if types[mt][0][2] == "struct" else "") + mt[1]
            trail = body[len(body.rstrip()):]
            if written:
                new_src = m.group("pre") + m.group("names") + m.group("sp") + new_type + m.group("rest") + trail + comment
            else:
                new_src = m.group("pre") + m.group("names") + " " + new_type + m.group("rest") + trail + comment
            old, off = unique_line(text, line - 1)
            new = old[:off] + new_src + "\n"
            assert new != old
            f = {"path": fp, "data": data, "text": text}
            note = (f"package-level var {vname} (line {line}) of {fp}, the file declaring {t[1]} (package {t[0]}, mentioned by "
                    f"{counts[t]} package-level values; the var's entry {'mentions' if mentions_t else 'does not mention'} it), "
                    f"retyped from {written!r} to {new_type!r} ({mt[1]}: {len(methods.get(mt, ()))} methods, the most in the package "
                    f"but {current!r})")
            ranking[tag] = [{"package": r[0], "type": r[1], "values": counts[r], "file": types[r][0][0]} for r in ranked[:8]]
            extra = {"type": t[1], "type_package": t[0], "values_mentioning": counts[t], "var": vname, "var_line": line,
                     "written_type": written, "new_type": new_type, "new_type_methods": len(methods.get(mt, ()))}
        elif tag == "newmeth":
            importers = collections.defaultdict(set)
            for fp in go_files:
                lines = texts[fp].decode("utf-8", "replace").split("\n")
                in_block = False
                for l in lines:
                    s = l.split("//")[0]
                    if in_block:
                        if s.strip().startswith(")"):
                            in_block = False
                            continue
                        mm = IMPORT_ITEM.match(s)
                    else:
                        if re.match(r"^\s*import\s*\(", s):
                            in_block = True
                            rest = s.split("(", 1)[1]
                            mm = IMPORT_ITEM.match(rest)
                        else:
                            mm = IMPORT_ONE.match(s)
                    if mm:
                        path = mm.group(1)
                        if path == module or path.startswith(module + "/"):
                            importers[path[len(module):].lstrip("/") or "."].add(fp)
                    if re.match(r"^\s*(func|type|var|const)\b", s) and not in_block:
                        break
            ranked = sorted(importers, key=lambda d: (-len(importers[d]), bkey(d)))
            pick = None
            for d in ranked:
                for t in structs_by_methods(d):
                    fp = types[t][0][0]
                    if fp in indexed and not fp.endswith("_test.go"):
                        pick = (d, t, fp)
                        break
                if pick:
                    break
            if pick is None:
                raise SystemExit("newmeth: no imported package with a struct")
            d, t, fp = pick
            names = sorted(parked, key=lambda n: (-parked[n], n))
            mname = next(n for n in names if n not in methods.get(t, set()))
            data = texts[fp]
            text = data.decode("utf-8", "surrogateescape")
            old = unique_tail(text)
            new = old + ("" if old.endswith("\n") else "\n") + f"func (x *{t[1]}) {mname}() {{}}\n"
            f = {"path": fp, "data": data, "text": text}
            note = (f"method {t[1]}.{mname} added at the end of {fp}: package {d} is imported by {len(importers[d])} Go files, "
                    f"{t[1]} is its struct with the most methods ({len(methods.get(t, ()))}), and {mname} is the member name of "
                    f"{parked[mname]} parked Go calls (the most among the names {t[1]} does not declare)")
            ranking[tag] = {"packages": [{"package": r, "files": len(importers[r])} for r in ranked[:6]],
                            "parked_members": [{"name": n, "calls": parked[n], "declared": n in methods.get(t, set())} for n in names[:8]]}
            extra = {"package": d, "importers": len(importers[d]), "type": t[1], "type_methods": len(methods.get(t, ())),
                     "method": mname, "parked_calls": parked[mname]}
        elif tag == "bigfn":
            ranked = sorted(go_files, key=lambda p: (-len(texts[p]), bkey(p)))
            fp = ranked[0]
            data = texts[fp]
            text = data.decode("utf-8", "surrogateescape")
            old = unique_tail(text)
            new = old + ("" if old.endswith("\n") else "\n") + NEW_FUNCTION
            f = {"path": fp, "data": data, "text": text}
            note = f"a one-line function at the end of the largest .go file ({len(data)} bytes)"
            ranking[tag] = [{"path": p, "bytes": len(texts[p])} for p in ranked[:5]]
            extra = {}
        else:
            raise SystemExit(f"no tag {tag}")
        ob, nb = old.encode("utf-8", "surrogateescape"), new.encode("utf-8", "surrogateescape")
        assert f["data"].count(ob) == 1, (tag, f["path"])
        edited = f["data"].replace(ob, nb, 1)
        old.encode("utf-8"), new.encode("utf-8")  # plain UTF-8, as ws_sync.py passes them
        edits[tag] = {"path": f["path"], "file_sha256": sha(f["data"]), "edited_sha256": sha(edited),
                      "file_bytes": len(f["data"]), "file_lines": f["text"].count("\n"), "old": old, "new": new,
                      "note": note, **extra}
    json.dump({"root": os.path.abspath(root), "module": module, "go_files": len(go_files), "head_rows": len(rows),
               "parked_go_member_calls": sum(parked.values()), "edits": edits, "ranking": ranking},
              open(out, "w", encoding="utf-8"), indent=1, sort_keys=True)
    for tag, e in edits.items():
        print(f"{tag}: {e['path']} sha256 {e['file_sha256'][:12]} -> {e['edited_sha256'][:12]}: {e['note']}")
        print(f"  old {e['old'][-160:]!r}")
        print(f"  new {e['new'][-160:]!r}")
        print(f"  ranking {json.dumps(ranking[tag])[:400]}")


main()
