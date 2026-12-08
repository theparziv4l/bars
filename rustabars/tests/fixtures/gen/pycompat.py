"""Generate tests/fixtures/pycompat/*.json from the unmodified Python builtins.

Run (from the repo's backend dir, isolated mode):
    cd /home/kali/bars/backend && python3 -I <this file>

Each output file is a JSON array of {"input": ..., "output": ...} cases.
Files are written with ensure_ascii=True so odd characters stay readable.
"""
import json
import os
import re
import shlex
import sys

sys.path.insert(0, "/home/kali/bars/backend")
from app.core.service_parser import strip_ansi  # noqa: E402

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "pycompat")


def write(name, cases):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, name + ".json"), "w") as f:
        json.dump([{"input": i, "output": o} for i, o in cases], f, indent=0, ensure_ascii=True)
        f.write("\n")
    print(name, len(cases))


# ---------------------------------------------------------------- py_str / json_dumps
# Inputs are JSON text so floats such as 1.0 / 1e16 survive; stored as the parsed value.
JSON_TEXTS = [
    '"hello"', '""', '" "', '"caf\\u00e9"', '"\\u4e2d\\u6587"', '"\\ud83d\\ude00"', '"a\\nb"', '"tab\\there"',
    '"it\'s"', '"say \\"hi\\""', '"both \' and \\""', '"back\\\\slash"', '"\\u0000nul"', '"\\u007f"',
    '"\\u0085next"', '"\\u2028sep"', '"\\u00a0nbsp"', '"\\u200bzwsp"', '"\\ufeffbom"', '"\\ue000pua"',
    '"\\u001b[0m"', '"line\\r\\n"', '"\\b\\f"',
    "true", "false", "null",
    "0", "1", "-1", "42", "123456789012", "9223372036854775807", "-9223372036854775808",
    "1.0", "-1.0", "0.0", "-0.0", "0.1", "0.5", "2.5", "1e16", "1e15", "1e-4", "1e-5", "1e-7", "1.5e300",
    "1e22", "1e21", "123456789.5", "0.30000000000000004", "100.0", "12345678901234567.0",
    "1e100", "5e-324", "1.7976931348623157e308", "3.14159", "1e+20",
    "[]", "{}", "[1, 2, 3]", '["a", "b"]', "[1.0, 2.5]", "[true, false, null]",
    '[[1, 2], [3]]', '[["x", ["y"]], []]', '{"k": 1}', '{"a": {"b": {"c": [1, {"d": null}]}}}',
    '{"name": "caf\\u00e9", "n": 1.0, "ok": true, "none": null, "list": ["it\'s", "q\\""]}',
    '{"z": 1, "a": 2, "m": 3}', '{"": ""}', '{"k": "v", "k2": [1, 2]}', '["it\'s", "\\u00e9", "\\n"]',
    '{"emoji": "\\ud83d\\ude00", "cjk": "\\u4e2d"}', '[1e16, 1e-5, 0.1]', '[null]', '[[]]', '[{}]',
    '{"a": [], "b": {}}', '"\\u00ad"', '"\\u3000"', '["\\u2003"]',
]
PY_VALUES = [json.loads(t) for t in JSON_TEXTS]
write("py_str", [(v, str(v)) for v in PY_VALUES])
write("json_dumps", [(v, json.dumps(v)) for v in PY_VALUES])

# ---------------------------------------------------------------- splitlines / split_ws
BREAKS = ["\n", "\r", "\r\n", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e", "\x1f", "\x85", " ", " ", "​", "　", "\xa0"]
LINES = [
    "", "\n", "\r\n", "\r", "a", "a\n", "a\nb", "a\n\nb", "\na", "a\r\nb\r\nc", "a\rb", "a\r\r\nb",
    "a\n\r", "a\r\n\r\n", "\r\n\r\n", "line1\nline2\n", " ", "  \n  ", "x\x85y", "x y z",
    "x\x0by\x0cz", "x\x1cy\x1dz\x1e", "x\x1fy", "x​y", "café\nnaïve", "\U0001f600\n\U0001f600",
    "PORT   STATE SERVICE\r22/tcp open ssh\r80/tcp open http", "a\n\n\n", "\n\n", "a\x85", "\x85", " ", " ",
    "a\x0b", "\x0c", "tab\tsep\nnext", "end\r", "mixed\r\nline\nbreaks\rhere\x0bnow\x0cdone\x1cx\x1dx\x1ex\x85x x ",
    "a\x00b\nc", "\r\n a \r\n", "trailing space \n next",
]
for b in BREAKS:
    LINES.append("p" + b + "q")
    LINES.append(b + b)
write("splitlines", [(s, s.splitlines()) for s in LINES])

WS = [
    "", " ", "  ", "\t", "\n", "a", "a b", "  a  b  ", "a\tb\nc", "a\r\nb", "a\x0bb\x0cc", "a\x1cb\x1dc\x1ed\x1fe",
    "a\x85b", "a\xa0b", "a b", "a b c", "a b c", "a b", "a b", "a　b",
    "a​b", "a᠎b", "a﻿b", "a\u0085", "　", "\x1f", "café naïve", "10.0.0.1 10.0.0.2\n10.0.0.3",
    "  leading", "trailing  ", "one", "  one  ", "a  \t \n b", "a\x00b c", "\U0001f600 \U0001f600", "x y z",
    "x‌y", "x⁠y", "-p 80,443 -sV", "a\x1b[0mb c", "\r\n", "a b\x1c", "\x1c\x1d\x1e\x1f", "a­b",
    "p:q r;s", "tab\tseparated\tvalues", "u v",
]
write("split_ws", [(s, s.split()) for s in WS])

# ---------------------------------------------------------------- shlex_quote
QUOTES = [
    "", " ", "a", "abc", "a b", "a'b", "'", "''", "'a'", "@%+=:,./-", "@", "%", "+", "=", ":", ",", ".", "/", "-", "_",
    "a_b-c.d/e", "ABC123", "hello world", "$HOME", "`id`", "$(id)", "a;b", "a|b", "a&b", "a>b", "a<b", "a*b", "a?b",
    "a[b]", "a{b}", "a#b", "a!b", "a~b", "a\\b", 'a"b', "a\nb", "a\tb", "café", "中文", "\U0001f600",
    "10.0.0.1", "10.0.0.0/24", "user:pass", "user@host", "--flag=value", "-p80,443", "O'Reilly", "a''b", "\\'",
    "a\x00b", "a\x7fb", "é", "٠", "a b c d", "~", "a^b", "a(b)", "tilde~name", "=", "x=y z",
]
write("shlex_quote", [(s, shlex.quote(s)) for s in QUOTES])

# ---------------------------------------------------------------- shlex_split
# Same configuration as core/service_parser.py:_command_executables.


def shlex_split_py(s):
    try:
        lex = shlex.shlex(s, posix=True, punctuation_chars=True)
        lex.whitespace_split = True
        return list(lex)
    except ValueError as e:
        return {"error": str(e)}


SPLITS = [
    "", " ", "nmap", "nmap -sV 10.0.0.1", "  nmap   -p-  host  ", "nmap\t-sV\n10.0.0.1", "a && b", "a&&b", "a || b", "a||b",
    "a ; b", "a;b", "a | b", "a|b", "a > b", "a>b", "a >> b", "a 2>&1", "a 2>&1 | b", "a >/dev/null 2>&1", "a & b",
    "(a; b)", "(a)", "((a))", "a;;b", "a&&&b", "a|&b", "a<b>c", "a <<< b", "a &", "&& a", "; a",
    "echo 'hello world'", 'echo "hello world"', "echo 'it'\"'\"'s'", 'echo "a \\"b\\" c"', "echo a\\ b", "echo 'a\\b'",
    'echo "a\\b"', 'echo "a\\$b"', 'echo "a\\`b"', "echo ''", 'echo ""', "echo a''b", "echo 'a'b'c'", "echo \"a\"'b'",
    "sh -c 'nmap -sV 10.0.0.1 && echo done'", 'bash -c "nmap host; ls"', "sudo -u root nmap host",
    "FOO=bar nmap host", "FOO='a b' cmd", "cmd # comment", "cmd #comment", "cmd a#b", "# only comment", "cmd 'a # b'",
    "cmd \"a # b\"", "cmd a # b\ncmd2", "cmd\n# c\ncmd2", "cmd a;# c", "cmd a&&b # c",
    "echo 'unterminated", 'echo "unterminated', "echo trailing\\", "echo 'a", "'", '"', "\\", "a\\", 'a"b',
    "timeout 5m nmap -sV x", "proxychains4 -q nmap x", "cd /tmp && ./run.sh --opt=1", "curl -s http://x/y?z=1&w=2",
    "curl 'http://x/y?z=1&w=2'", "echo ~/file *.txt a?b", "café été", "中文 arg", "echo $HOME ${X} $(id) `id`",
    "a=b c=d", "--flag=value -x", "a\x00b", "a  \t  b", "echo a\\\nb", "a\\ \\ b", "a'\\'b", 'a"\'"b', "a`b", "a$b",
    "nmap -oN out.txt 10.0.0.0/24 -p 1-1000", "nxc smb nmap_hosts.txt", "ssh user@host 'ls -la; whoami'",
    "echo a|b;c&d(e)f<g>h", "a|", "|a", "a>", ">a", "2>&1", ">&2", "a ; ; b", "a  ;  b", "a;  b", "a  ;b",
    "x'y z'w", 'x"y z"w', "ßà ÿ", "× ÷", "a,b c:d e+f g%h @i", "a~b a-b a.b a/b a*b a?b a=b",
]
write("shlex_split", [(s, shlex_split_py(s)) for s in SPLITS])

# ---------------------------------------------------------------- findall
# input: {"pattern", "flags" ("" or "mi" = MULTILINE|IGNORECASE as in core/parser.py), "text"}


def findall_py(pattern, flags, text):
    f = 0
    if "m" in flags:
        f |= re.MULTILINE
    if "i" in flags:
        f |= re.IGNORECASE
    return re.findall(pattern, text, f)


FA = [
    # zero groups
    (r"\d+", "", "a1 b22 c333"), (r"\d+", "", "none"), (r"\d+", "", ""), (r"\w+", "", "hello world"),
    (r"port (\d+)$", "mi", "Port 22\nport 80\nport 8080 open"), (r"^\w+", "mi", "one\ntwo\nthree"), (r"^\w+", "", "one\ntwo"),
    (r"foo", "mi", "Foo FOO foo"), (r"foo", "", "Foo FOO foo"), (r"[a-f0-9]{4}", "", "dead beef cafe 12"),
    (r"\b\w", "", "ab cd"), (r"\bfoo\b", "", "foo foobar foo"), (r"\d+\.\d+\.\d+\.\d+", "", "10.0.0.1 and 192.168.1.254 end"),
    (r"https?://[^\s]+", "", "see http://a.b/c and https://d.e"), (r".", "", "ab\ncd"), (r".+", "", "ab\ncd"), (r"$", "mi", "a\nb"),
    # one group
    (r"port (\d+)", "mi", "PORT 22 port 80"), (r"(\d+)", "", "a1 b22"), (r"user=(\w+)", "", "user=bob user=alice"), (r"(a)?b", "", "b ab b"),
    (r"(\w+)@", "", "x@y.z a@b"), (r"(\d+)?x", "", "x 1x"), (r"(?:ab)+(c)", "", "ababc abc"), (r"(?P<n>\d+)", "", "1 22"),
    (r"(\w*)", "", "ab cd"), (r"(.*)", "", "ab\ncd"), (r"([a-z]+)\s*=\s*(?:\")?", "", 'k = "v'), (r"(x)|y", "", "x y x"),
    # two or more groups
    (r"(\d+)/(tcp|udp)", "", "22/tcp 53/udp 80/tcp"), (r"(\w+)=(\w+)", "", "a=b c=d"), (r"(a)|(b)", "", "a b a"),
    (r"(a)(b)?", "", "ab a ab"), (r"(\w)(\d)?(\s)?", "", "a1 b c2"), (r"(a)(b)(c)", "", "abc abc"), (r"(\d+)\.(\d+)\.(\d+)\.(\d+)", "", "10.0.0.1"),
    (r"(?P<k>\w+): (?P<v>.*)", "mi", "Host: a\nUser: b"), (r"(x)?(y)?", "", "xy"), (r"((a)b)", "", "ab"),
    (r"(\d+)(?:/)(\w+)", "", "1/a 2/b"),
    # empty-match iteration (Python 3.7+: empty match allowed right after a non-empty one)
    (r"\d*", "", "a1"), (r"\d*", "", "12ab34"), (r"\d*", "", ""), (r"x*", "", "axxb"), (r"a*", "", "baac"), (r"\b", "", "ab cd"),
    (r"^", "mi", "a\nb"), (r"", "", "abc"), (r"", "", ""), (r"(\d*)", "", "a1"), (r"(\d*)(x?)", "", "1xa"), (r"\s*", "", "a b"),
    (r"(?:)", "", "ab"), (r"a?", "", "aab"), (r"[a-z]*", "", "ab1cd"), (r"\w*?x", "", "aaxbx"),
    # unicode
    (r"\w+", "", "café naïve"), (r"(\w)(\w)", "", "éè ab"), (r"\d+", "", "١٢ 12"), (r".", "", "\U0001f600a"),
    (r"é+", "", "éé e"), (r"(?i)straße", "", "STRAßE"), (r"[^\x00-\x7f]+", "", "abéècd中"),
    # misc anchors / alternation
    (r"^(\d+)/tcp\s+(\w+)", "mi", "22/tcp open\n80/tcp closed\nx"), (r"(?m)^a$", "", "a\nb\na"), (r"a|ab", "", "abab"), (r"ab|a", "", "abab"),
    (r"(a|ab)(c|bcd)", "", "abcd"), (r"\r?\n", "", "a\r\nb\nc"), (r"[\r\n]+", "", "a\r\n\nb"), (r"\x1b\[[0-9;]*m", "", "\x1b[31mred\x1b[0m"),
]
write("findall", [({"pattern": p, "flags": f, "text": t}, findall_py(p, f, t)) for p, f, t in FA])

# ---------------------------------------------------------------- strip_ansi
ANSI = [
    "", "plain", "\x1b[0m", "\x1b[31mred\x1b[0m", "\x1b[1;32mgreen\x1b[0m text", "\x1b[?25l", "\x1b[?25h", "\x1b[2K\x1b[1G", "\x1b[38;5;196mx",
    "\x1b[38;2;1;2;3mx", "\x1b]0;title\x07rest", "\x1b]0;title\x07", "\x1b]8;;http://x\x07link\x1b]8;;\x07", "a\x1b]0;t\x07b\x1b[0mc",
    "\x1b[", "\x1b[0", "\x1b[0;", "\x1b", "\x1b]", "\x1b]0;unterminated", "\x1b]0;multi\nline\x07tail", "\x1b[K", "\x1b[1A\x1b[2K", "\x1b[m",
    "\x1b[31;1;4m", "\x1b[?1049h", "\x1b[>c", "\x1b[0 q", "\x1b(B", "\x1b[0m\x1b[0m\x1b[0m", "\x1b[31m\x1b]0;t\x07\x1b[0m", "\x1b[999999m",
    "\x1b[Z", "\x1b[z", "\x1b[0Mx", "\x1b[;m", "\x1b[?m", "\x1b[1;2;3;4;5;6;7;8;9;0m", "\x1b[1:2m", "\x1b[ m", "\x1b\x1b[0m", "\x1b[\x1b[0m",
    "café \x1b[31mé\x1b[0m", "\x07bell", "\x1b]\x07", "\x1b]a\x07\x1b]b\x07", "\x1b]a\x07b\x07", "line1\r\x1b[0mline2", "port 22\x1b[0m",
    "PORT \x1b[32m22/tcp\x1b[0m open", "\U0001f600\x1b[0m", "x\x1b[0my\x1b[1mz", "\x9b31m", "\x1b[31 m", "[31m",
]
write("strip_ansi", [(s, strip_ansi(s)) for s in ANSI])
