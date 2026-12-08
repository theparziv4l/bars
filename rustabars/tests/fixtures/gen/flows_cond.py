"""Golden generator for src/flows/cond.rs.

Run: python3 -I tests/fixtures/gen/flows_cond.py   (from rustabars/)

Loads the unmodified `_SAFE_CMP`, `_coerce_num`, `safe_eval_condition` source from
backend/app/core/flow_manager.py (without importing the app, which has side effects)
and wraps them in the same fail-open policy as `FlowManager._evaluate_condition`.
Each case is written to tests/fixtures/flows_cond/NNN.json as
{"input": <rendered condition>, "output": {"value": bool, "error": bool}}.
"""
import ast
import json
import operator as _operator
import os

BACKEND = "/home/kali/bars/backend"
HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "flows_cond")

src_path = os.path.join(BACKEND, "app/core/flow_manager.py")
with open(src_path, encoding="utf-8") as f:
    source = f.read()
tree = ast.parse(source)
wanted = {"_SAFE_CMP", "_coerce_num", "safe_eval_condition"}
chunks = []
for node in tree.body:
    name = None
    if isinstance(node, ast.FunctionDef):
        name = node.name
    elif isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
        name = node.targets[0].id
    if name in wanted:
        chunks.append(ast.get_source_segment(source, node))
assert len(chunks) == 3, chunks
ns = {"ast": ast, "_operator": _operator}
exec("\n\n".join(chunks), ns)
safe_eval_condition = ns["safe_eval_condition"]


def run(expr):
    """Mirror of _evaluate_condition after rendering: fail open on any error."""
    try:
        return {"value": safe_eval_condition(expr), "error": False}
    except Exception:
        return {"value": True, "error": True}


CASES = [
    # --- grammar: constants and truthiness
    "1", "0", "0.0", "0.5", "''", "'x'", '""', "True", "False", "None", "...",
    "[]", "[0]", "()", "(0,)", "(1, 2)", "b''", "b'a'", "0j", "2j", "nan",
    # --- boolean operators
    "1 and 0", "1 and 2", "0 or 0", "0 or 'a'", "not 0", "not 1", "not not 1",
    "1 and 0 or 1", "not 1 == 2", "not 1 == 1",
    "1 or foo", "0 and foo", "foo or 1",
    # --- comparisons and coercion
    "'80' == 80", "80 == '80'", "'80' == '80'", "' 80 ' == 80", "'80.0' == 80",
    "'80.5' > 80", "'abc' == 'abc'", "'abc' != 'abd'", "'1_000' == 1000",
    "'+5' == 5", "'-5' == -5", "'-5' == '-5'", "'5' < '10'", "'a' < 'b'",
    "'a' < 1", "1 < 'a'", "'a' == 1", "1 == 1.0", "True == 1", "True < 2",
    "'1' == True", "None == None", "None == 0", "None < 1",
    "'inf' == 'infinity'", "'nan' == 'nan'", "'nan' != 'nan'", "'inf' > 1000000",
    "'1e3' == 1000", "'0x10' == 16", "0x10 == 16", "0b101 == 5", "0o17 == 15",
    "1_000 == 1000", "1e3 == 1000", "1.5e1 == 15", ".5 < 1", "5. == 5",
    "'1_0.5' == 10.5", "'1__0' == 10", "'_1' == 1", "'1_' == 1", "'1e1_0' > 1",
    "'1 0' == 10", "'\\t7\\n' == 7", "'' == 0", "' ' == 0",
    "1 < 2 < 3", "1 < 3 < 2", "1 < 2 > 1", "1 == 1 == 1", "1 < 2 < 'a'",
    "2 < 1 < foo", "1 < 2 < foo", "2 < 1 < foo.bar(1)", "1 > 2 < lambda: 1",
    "1 is 1", "1 is not 2", "2 < 1 is 3", "1 < 2 is 3",
    # --- in / not in
    "80 in [80, 443]", "'80' in [80, 443]", "'80' in ['80']", "80 in ['80']",
    "'22' in (22, 80)", "5 not in [1, 2]", "5 not in [5]", "'a' in 'abc'",
    "'' in 'abc'", "'ab' not in 'abc'", "1 in 'abc'", "'1' in '123'", "'1' in 1",
    "1 in 5", "1 in None", "None in [None]", "[1] in [[1], 2]", "[1, 2] == (1, 2)",
    "[1, 2] < [1, 3]", "[1, 2] < [1, 2, 0]", "[] < [1]", "[1, 'a'] < [1, 2]",
    "[1] == [True]", "[1.0] == [1]", "'80' in [['80']]", "1 in b'\\x01'",
    "300 in b'a'", "b'a' in b'abc'", "'a' in b'abc'", "b'a' == 'a'", "b'a' == b'a'",
    "b'a' < b'b'", "True in [1]", "1 in (True,)",
    # --- strings: escapes, prefixes, concatenation
    "'a' 'b' == 'ab'", "'a\\x41' == 'aA'", "'\\u0041' == 'A'", "'\\U00000041' == 'A'",
    "'\\101' == 'A'", "'\\n' == '\\x0a'", "r'\\n' == '\\\\n'", "'\\q' == '\\\\q'",
    "'it\\'s' == \"it's\"", "'''a\nb''' == 'a\\nb'", "u'x' == 'x'", "'a' b'b'",
    "f'a' == 'a'", "'unterminated", "'a\nb'",
    "'café' == 'café'", "'é' > 'z'", "b'é'",
    # --- syntax and whitespace
    "", "   ", "\n", "# only a comment", "1 == 1  # trailing comment",
    "(1 ==\n 1)", "1 ==\n1", "1\n", "\t1", "1 \\\n == 1", "1 == 1)", "((1 == 1)",
    "1 == == 1", "== 1", "1 ==", "1 1", "1;2", "1 = 1", "1 == 1 and", "not",
    "1 if 1 else 0", "0 if 1 else 1", "1 <> 2", "$", "1 ? 2", "`1`",
    "[1, 2", "[1, 2,]", "[1,, 2]", "(1,)", "(,)", "[,]", "[[1]] == [[1]]",
    # --- unsupported nodes (evaluated, so fail open)
    "true", "false", "foo == 1", "x", "None == none", "1 + 1 == 2", "2 * 3",
    "-1 < 0", "-1", "+1", "~1", "1 == -1", "not -1", "1 ** 2", "1 // 1", "1 % 2",
    "1 << 2", "1 | 2", "1 & 2", "1 ^ 2", "1 @ 2",
    "len('a') == 1", "'a'.upper() == 'A'", "'abc'[0] == 'a'", "'abc'[0:2]",
    "{} == {}", "{1} == {1}", "{1: 2} == {1: 2}", "[x for x in [1]]", "lambda: 1",
    "(yield)", "[*[1]]", "(x := 1)", "__import__('os')", "1 if", "await x",
    # --- numeric literal edge cases
    "01 == 1", "00 == 0", "0_0 == 0", "1_ == 1", "1__0 == 10", "1abc", "1.5.5",
    "0xg", "0b2", "0o8", "1e == 1", "1e5 == 100000", "1E5 == 1e5", "1_0.0_1 > 10",
    "012.5 > 12", "0j == 0", "1j == 1j", "1j < 2j", "1j == 1",
    "99999999999999999999 > 1", "99999999999999999999 == 99999999999999999999",
    "100000000000000000000000000000000000000000000000000 > 1",
    "'99999999999999999999' == 99999999999999999999",
    "1e999 > 1", "1e999 == 1e999",
    # --- rendered-condition shapes seen in flows
    '"open" == "open"', '"" == ""', '"" == "x"', '"{unresolved}" == "x"',
    "{unresolved} == 1", "'22/tcp' == '22/tcp'", "'22' in '22/tcp 80/tcp'",
    '"true" == "true"', '"True" == True', '"80" == "80" and "443" == "443"',
    '"80" == "81" or "443" == "443"', '"80" == "81" or "443" == "444"',
    "'1.2.3' == '1.2.3'", "'1.2.3' > 1", "'10.0.0.1' == '10.0.0.1'",
    "'10.0.0.1' != ''", "'' != ''",
]


def main():
    os.makedirs(OUT, exist_ok=True)
    for name in os.listdir(OUT):
        if name.endswith(".json"):
            os.remove(os.path.join(OUT, name))
    assert len(set(CASES)) == len(CASES), "duplicate case"
    for i, expr in enumerate(CASES, 1):
        case = {"input": expr, "output": run(expr)}
        with open(os.path.join(OUT, f"{i:03d}.json"), "w", encoding="utf-8") as f:
            json.dump(case, f, ensure_ascii=False, indent=1, sort_keys=True)
            f.write("\n")
    print(f"wrote {len(CASES)} cases to {OUT}")


if __name__ == "__main__":
    main()
