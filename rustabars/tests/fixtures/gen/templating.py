"""Generate tests/fixtures/templating/{engine_cases,corpus_cases}.json from the unmodified Python engine.

Run (isolated mode):
    python3 -I <this file>

Expected values are what the PYTHON engine produces. The Rust port changes a few
of them on purpose (F16: `${...}` literal, `{{` / `}}` escapes); the Rust test
lists those cases explicitly instead of editing the goldens.
The corpus half reads the library JSON files shipped in the repo root (no engagement data).
"""
import json
import os
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, "/home/kali/bars/backend")
from app.core.templating import template_engine as E  # noqa: E402

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "templating")
os.makedirs(OUT, exist_ok=True)

# ---------------------------------------------------------------- engine cases
NASTY = ["P@ss$w0rd!", "a'b\"c", "x;id`whoami`$(id)", "back\\slash", "with space", "*", "", "tab\there", "line1\nline2", "café ü", "-rf", "a=b", "~/x", "#c", "{x}", "%s", "''", "​"]
cases = []


def add(name, tpl, vars=None, shell=False, outs=None, names=None, latest=None):
    un = []
    out = E.render(tpl, vars or {}, execution_outputs=outs, item_name_to_execution=names,
                   latest_item_name_to_execution=latest, unresolved=un, shell=shell)
    cases.append(dict(name=name, template=tpl, variables=vars or {}, shell=shell,
                      execution_outputs=outs, item_name_to_execution=names,
                      latest_item_name_to_execution=latest, expected=out, expected_unresolved=un))


for i, pw in enumerate(NASTY):
    for tn, t in [("bare", "-p {p}"), ("single", "-p '{p}'"), ("double", '-p "{p}"'), ("embedded", "a/{p}@h")]:
        for sh in (True, False):
            add(f"nasty{i}-{tn}-shell{sh}", t, {"p": pw}, sh)
# value types
for i, v in enumerate([0, 1, 1.5, True, False, None, [], [1, 2], ["a b", "c"], ["x'y"], {"a": 1}, {"a": [1, True, None]}, "", " ", "  a   b  ", [[1, 2], [3]], [None, True, 2.0], 10**20, 1e20, 1e-7, 2.50]):
    for sh in (True, False):
        for t in ("v={v}", "v='{v}'", 'v="{v}"'):
            add(f"type{i}-{t}-{sh}", t, {"v": v}, sh)
# unresolved / syntax edge cases
edge = ["{a}", "{a} {a} {b}", "{ a }", "{1a}", "{a-b}", "{a.b}", "{a.b.c}", "{{a}}", "{a}}", "{{a}", "${a}", "$a {a}", "{A}", "{a_1}", "{_a}", "{a.}", "{.a}", "{ a.b }", "{1.x}", "{1.x[0]}", "{1.x[*]}", "{1.x[9]}", "{1.x.y}", "{1.y.z[1].w}", "{latest:Scan.x}", "{latest:1.x}", "{Scan.x}", "{Nmap Scan.x}", "{my-item.x}", "{Item (A).x}", "{latest:}", "{latest:a}", "{latest}", "{é}", "{a\n}", "awk '{print}'", "awk '{print $1}'", "{ echo a.b; }", "{ for d in $(cat {a}); do echo $d; done; }", "a{a}b{b}c", "{a}{a}"]
for t in edge:
    for sh in (True, False):
        add(f"edge-{t!r}-{sh}", t, {"a": "A1", "b": "B2", "A": "UP", "a_1": "u1", "_a": "us", "a-b": "dash"}, sh,
            outs={1: {"x": [10, 20, 30], "y": {"z": [{"w": "deep"}, {"w": "deep2"}]}, "p": {"value": 80, "data_type": "int"}}, 2: {"x": "two"}},
            names={"Scan": 1, "Nmap Scan": 1, "my-item": 2}, latest={"Scan": 2, "Nmap Scan": 2})
# output refs with unwrap
outs = {5: {"ports": {"value": [22, 80], "data_type": "list", "match_count": 2}, "emp": {"value": "", "data_type": "string"}, "nov": {"value": None, "data_type": "string"}, "flag": {"value": True, "data_type": "bool"}, "d": {"value": 1}, "z": 0, "f": False, "e": "", "n": None, "l": [], "arr": ["a", {"k": 1}]}}
for t in ["{5.ports}", "{5.ports[0]}", "{5.ports[*]}", "{5.ports[2]}", "{5.emp}", "{5.nov}", "{5.flag}", "{5.d}", "{5.z}", "{5.f}", "{5.e}", "{5.n}", "{5.l}", "{5.arr}", "{5.arr[1].k}", "{5.arr[1]}", "{5.missing}", "{9.ports}", "{5.ports.value}", "{5.ports[0][0]}"]:
    for sh in (True, False):
        add(f"out-{t}-{sh}", t, {}, sh, outs=outs, names={}, latest={})
# simple var falsy values
for i, v in enumerate([0, False, "", None, [], {}]):
    add(f"falsy{i}", "x={a}", {"a": v}, False)
    add(f"falsy{i}-sh", "x={a}", {"a": v}, True)
# quote-state tricky
qs = ["echo '{a}' \"{a}\" {a}", "echo 'it\\'s {a}'", "echo \"esc \\\" {a}\"", "echo \\'{a}", "echo \\\" '{a}'", "echo '' {a}", "echo \"'\" {a}", "echo '\"' {a}", "echo \"a\"'{a}'", "echo # it's {a}", "cat <<'EOF'\nit's {a}\nEOF", "echo $(echo '{a}')", "echo `x` '{a}", "echo \"{a}", "echo '{a}"]
for t in qs:
    for v in ["P@ss$w0rd!", "a'b\"c\\d`e", "sp ace"]:
        add(f"qs-{t!r}-{v!r}", t, {"a": v}, True)
with open(os.path.join(OUT, "engine_cases.json"), "w") as f:
    json.dump(cases, f, indent=1, ensure_ascii=False)
print("engine_cases", len(cases))

# ---------------------------------------------------------------- corpus cases
files = ["external-network-library.json", "full_library_export_2026-07-27.json", "pci-dss-library.json", "suggested-library.json", "backend/library_seed.json", "backend/full_library_export_2026-07-24_findings-enriched.json"]
seen = {}
for fn in files:
    d = json.load(open("/home/kali/bars/" + fn))
    for g in d["checklists"]["groups"]:
        for it in g["items"]:
            t = it.get("command_template") or ""
            seen.setdefault(t, []).append(f"{fn}::{g['name']}::{it['name']}")
fixed = {"username": "bob", "password": "P@ss$w0rd!'\"`;x", "domain": "corp.local", "target": "10.0.0.5", "targets": "/tmp/bars/batch_7_targets.txt", "ports": [22, 80, 443], "pdcip": "10.0.0.10", "speed": "4"}
out = []
for t, srcs in seen.items():
    vs = {}
    for m in E.VARIABLE_PATTERN.finditer(t):
        k = m.group("simple_var")
        if k:
            vs[k] = fixed.get(k, f"val_{k}")
    un = []
    r = E.render(t, vs, unresolved=un, shell=True)
    un2 = []
    r2 = E.render(t, vs, unresolved=un2, shell=False)
    out.append(dict(sources=srcs[:3], template=t, variables=vs, expected_shell=r, expected_unresolved_shell=un, expected_raw=r2))
with open(os.path.join(OUT, "corpus_cases.json"), "w") as f:
    json.dump(out, f, indent=1, ensure_ascii=False)
print("corpus_cases", len(out), sum(1 for o in out if o["expected_unresolved_shell"]))
