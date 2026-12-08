"""Generate tests/fixtures/parse_output/*.json from the unmodified Python parser.

Run (from the repo's backend dir, isolated mode):
    cd /home/kali/bars/backend && python3 -I <this file>

Inputs are hand-written. `cmd:` extractors run against a deterministic fake
executor described by each case's "commands" table: command -> {exit_code,
stdout, stderr}; "{stdin}" inside stdout is replaced by the run's stdout, and
an unknown command fails with exit 127.
"""
import asyncio
import json
import os
import sys

sys.path.insert(0, "/home/kali/bars/backend")
from app.core.notifications import coerce_alert_severity  # noqa: E402
from app.core.parser import output_parser  # noqa: E402

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "parse_output")


def write(name, cases):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, name + ".json"), "w") as f:
        json.dump([{"input": i, "output": o} for i, o in cases], f, indent=0, ensure_ascii=True)
        f.write("\n")
    print(name, len(cases))


# ------------------------------------------------------------------ extraction

NMAP = (
    "Starting Nmap 7.94 ( https://nmap.org )\n"
    "Nmap scan report for web01.example.test (10.0.0.5)\n"
    "PORT     STATE SERVICE VERSION\n"
    "22/tcp   open  ssh     OpenSSH 8.9\n"
    "80/tcp   open  http    nginx 1.18\n"
    "443/tcp  closed https\n"
    "5353/udp open  mdns\n"
    "Service Info: OS: Linux\n"
)

CREDS = "user=alice pass=Secret1\nUSER: Bob  PWD: hunter2\nlogin admin\n"

ANSI = "\x1b[32mport 80\x1b[0m open\n\x1b[1;31mport 443\x1b[0m closed\n\x1b]0;title\x07done\n"

NO_TRAILING = "first line\nsecond 42\nlast 7"

NUMS = "count: 12\nratio: 1.5\nneg: -3\nsci: 1e5\nsp:  8 \n"

UNI = "naïve café 12\nΣίσυφος ß straße\n日本語 123\n"

# (id, stdout, output_regex, commands)
EXTRACT_CASES = [
    ("whole_match_no_groups", NMAP, {"ports": r"\d+/(?:tcp|udp)\s+open"}, {}),
    ("one_group", NMAP, {"open_ports": r"(\d+)/tcp\s+open"}, {}),
    ("two_groups_first_nonempty", NMAP, {"p": r"(\d+)/(tcp|udp)\s+open"}, {}),
    ("three_groups", NMAP, {"svc": r"(\d+)/(tcp|udp)\s+open\s+(\S+)"}, {}),
    ("optional_group_unmatched_first", "a1\nb2\n", {"m": r"(x)?(\w)(\d)"}, {}),
    ("first_group_empty_second_set", "k=v\nk=\n", {"m": r"(z*)=(\w*)"}, {}),
    ("all_groups_empty", "abc\n", {"m": r"(z*)(y*)"}, {}),
    ("nested_groups", "id: ab12\n", {"m": r"((a)(b))(\d+)"}, {}),
    ("case_insensitive_default", "ERROR one\nerror two\nError three\n", {"e": r"error (\w+)"}, {}),
    ("multiline_anchors", "alpha\nbeta\ngamma\n", {"starts": r"^(\w)", "ends": r"(\w)$"}, {}),
    ("dollar_before_newline", "a b\nc d\n", {"last": r"(\w)$"}, {}),
    ("dot_excludes_newline", "one\ntwo\n", {"d": r"(o.*)"}, {}),
    ("no_match_key_omitted", NMAP, {"none": r"zzz(\d+)", "ok": r"report for (\S+)"}, {}),
    ("all_no_match", "nothing here\n", {"a": r"\d+", "b": r"xyz"}, {}),
    ("key_order_preserved", NMAP, {"zeta": r"(ssh)", "alpha": r"(http)", "mid": r"(nginx)"}, {}),
    ("ansi_stripped_before_regex", ANSI, {"p": r"port (\d+)$", "q": r"port (\d+) open", "d": r"^(done)$"}, {}),
    ("ansi_osc", "\x1b]0;title\x07hello\n", {"h": r"^(hello)$"}, {}),
    ("credentials", CREDS, {"u": r"(?:user(?:name)?|login)[\s:=]+(\S+)", "p": r"(?:pass(?:word)?|pwd)[\s:=]+(\S+)"}, {}),
    ("url_pattern", "see https://a.test/x?y=1 and http://b.test/z.\n", {"urls": r"https?://[^\s<>\"']+"}, {}),
    ("empty_match_digits_star", "ab12cd3\n", {"n": r"\d*"}, {}),
    ("empty_match_optional", "abc\n", {"n": r"x?"}, {}),
    ("empty_match_anchor_line", "a\n\nb\n", {"n": r"^$"}, {}),
    ("empty_input", "", {"a": r"\w+", "b": r"x*"}, {}),
    ("unicode_text", UNI, {"words": r"(\w+)", "num": r"(\d+)"}, {}),
    ("unicode_case_fold", "STRASSE Straße\n", {"s": r"(stra\w+)"}, {}),
    ("crlf_text", "one\r\ntwo\r\n", {"w": r"(\w+)$", "all": r"(\w+)"}, {}),
    ("no_trailing_newline", NO_TRAILING, {"n": r"(\d+)$", "w": r"^(\w+)"}, {}),
    ("repeat_group_last_wins", "abcd\n", {"g": r"(?:(\w))+"}, {}),
    ("alternation_groups", "foo=1 bar=2\n", {"m": r"(foo)=(\d)|(bar)=(\d)"}, {}),
    ("lazy_and_classes", "<a><bb><ccc>\n", {"tags": r"<(.+?)>"}, {}),
    ("escapes", "tab\there\n", {"t": r"(\w+)\t(\w+)"}, {}),
    ("mixed_cmd_and_regex", NMAP,
     {"ports": r"(\d+)/tcp\s+open", "lines": "cmd:count"},
     {"count": {"exit_code": 0, "stdout": "8\n", "stderr": ""}}),
    ("cmd_int", "x", {"n": "cmd:num"}, {"num": {"exit_code": 0, "stdout": "  42\n", "stderr": ""}}),
    ("cmd_float", "x", {"n": "cmd:flt"}, {"flt": {"exit_code": 0, "stdout": "1.50\n", "stderr": ""}}),
    ("cmd_string", "x", {"n": "cmd:str"}, {"str": {"exit_code": 0, "stdout": "hello world\n", "stderr": ""}}),
    ("cmd_empty_stdout", "x", {"n": "cmd:empty"}, {"empty": {"exit_code": 0, "stdout": "", "stderr": ""}}),
    ("cmd_whitespace_only", "x", {"n": "cmd:ws"}, {"ws": {"exit_code": 0, "stdout": " \n\t \n", "stderr": ""}}),
    ("cmd_gets_stdin_raw_ansi", "\x1b[31mred\x1b[0m\nline2\n", {"echo": "cmd:cat"},
     {"cat": {"exit_code": 0, "stdout": "{stdin}", "stderr": ""}}),
    ("cmd_failure_is_error", "out", {"k": "cmd:false"}, {"false": {"exit_code": 1, "stdout": "", "stderr": "boom\n"}}),
    ("cmd_failure_empty_stderr", "out", {"k": "cmd:fail"}, {"fail": {"exit_code": 2, "stdout": "ignored", "stderr": ""}}),
    ("cmd_failure_stdout_ignored", "out", {"k": "cmd:partial"},
     {"partial": {"exit_code": 3, "stdout": "partial output\n", "stderr": "  bad thing  \n"}}),
    ("cmd_unknown_command", "out", {"k": "cmd:nope --x"}, {}),
    ("cmd_prefix_empty_command", "out", {"k": "cmd:"}, {"": {"exit_code": 0, "stdout": "ran\n", "stderr": ""}}),
    ("cmd_success_text_starts_extraction_failed", "out", {"k": "cmd:sneaky"},
     {"sneaky": {"exit_code": 0, "stdout": "Extraction Failed: not really\n", "stderr": ""}}),
    ("cmd_prefix_case_sensitive", "CMD:x", {"k": "CMD:(\\w)"}, {}),
    ("cmd_failure_keeps_other_keys", "port 80\n", {"bad": "cmd:false", "good": r"port (\d+)"},
     {"false": {"exit_code": 1, "stdout": "", "stderr": "nope"}}),
    ("invalid_regex_only_loses_its_key", "port 80 open", {"bad": "([", "good": r"port (\d+)"}, {}),
    ("invalid_regex_unclosed_group", "x", {"a": "(abc"}, {}),
    ("invalid_regex_dangling_quantifier", "x", {"a": "*abc", "b": "+"}, {}),
    ("invalid_regex_bad_range", "x", {"a": "[z-a]"}, {}),
    ("invalid_regex_unterminated_class", "x", {"a": "[abc"}, {}),
    ("invalid_regex_trailing_backslash", "x", {"a": "abc\\"}, {}),
    ("invalid_regex_error_value_text", "x", {"p": "(?P<n"}, {}),
    ("invalid_among_valid_order", "a1\n", {"first": r"(a)", "bad": "(", "last": r"(\d)"}, {}),
    ("numbers_as_values", NUMS, {"all": r"(-?[\d.e]+)"}, {}),
]


def make_executor(commands, stdin_text):
    async def executor(cmd, cwd):
        spec = commands.get(cmd)
        if spec is None:
            return {"exit_code": 127, "stdout": "", "stderr": f"sh: 1: {cmd}: not found\n"}
        return {
            "exit_code": spec["exit_code"],
            "stdout": spec["stdout"].replace("{stdin}", stdin_text),
            "stderr": spec["stderr"],
        }
    return executor


def match_count(r):
    return len(r.raw_matches)


extract_cases = []
for cid, stdout, regex, commands in EXTRACT_CASES:
    res = asyncio.run(output_parser.parse_output(
        stdout, regex, command_executor=make_executor(commands, stdout)))
    out = {
        "extracted": [{"key": k, "value": r.value, "data_type": r.data_type} for k, r in res.items()],
        "parsed_output": output_parser.to_json(res),
    }
    extract_cases.append(({"id": cid, "stdout": stdout, "output_regex": regex, "commands": commands}, out))
write("extract", extract_cases)


# ------------------------------------------------------------------ alerts
# Python streams one stdout line plus "\n" per chunk through
# process_output_chunk -> detect_alerts -> coerce_alert_severity; a raised
# error loses that chunk's alerts. `evidence` is matched_text, else the
# context line, else "" (what findings and the report print).

def chunks(stdout):
    parts = stdout.split("\n")
    if parts and parts[-1] == "":
        parts.pop()
    return [p + "\n" for p in parts]


def run_alerts(stdout, patterns):
    out = []
    for chunk in chunks(stdout):
        try:
            detected = output_parser.detect_alerts(chunk, patterns)
        except Exception:
            detected = []
        for d in detected:
            out.append({
                "severity": coerce_alert_severity(d["severity"]).value,
                "pattern": d["pattern"],
                "matched_text": d["matched_text"],
                "line": d["line"],
                "evidence": d["matched_text"] or d["line"] or "",
            })
    return out


SCAN = (
    "Starting scan\n"
    "  | smb-vuln-ms17-010: VULNERABLE\n"
    "Found CVE-2017-0143 on host\n"
    "anonymous login allowed\n"
    "Potentially risky method: PUT\n"
    "all fine here\n"
    "\n"
    "CVE-2020-1472 and CVE-2021-34527 in one line\n"
    "ok done\n"
)

ALERT_CASES = [
    ("critical_and_warning", SCAN,
     {"critical": ["VULNERABLE", r"CVE-\d{4}-\d+"], "warning": ["potentially risky", "Anonymous"]}),
    ("severity_aliases", "HIGH one\nmedium two\nLow three\nwarn four\nbogus five\nInfo six\nWARNING seven\n",
     {"HIGH": ["high"], "medium": ["medium"], "Low": ["low"], "warn": ["warn"], "bogus": ["bogus"],
      "Info": ["info"], " Warning ": ["warning"]}),
    ("dict_order_then_list_order", "alpha beta\n",
     {"info": ["beta", "alpha"], "critical": ["alpha"]}),
    ("one_alert_per_match_in_line", "a1 a2 a3\n", {"low": [r"a\d"]}),
    ("first_group_only", "key=abc other=def\n", {"high": [r"(\w+)=(\w+)"]}),
    ("first_group_empty", "abc\n", {"high": [r"(x*)(b)"]}),
    ("single_group", "token: S3CR3T\n", {"critical": [r"token: (\w+)"]}),
    ("case_insensitive_flag", "A VULNERABLE host\nA vulnerable host\n", {"critical": ["vulnerable"]}),
    ("anchors_per_line_chunk", "foo\nbar foo\nfoo bar\n", {"info": [r"^foo", r"foo$"]}),
    ("dollar_and_newline", "end\n", {"info": [r"end$", r"end\s"]}),
    ("matched_text_spans_newline_line_none", "ok\nfine\n", {"info": [r"ok\s"]}),
    ("empty_match_first_line", "text\n", {"info": [r"x*"]}),
    ("empty_line_chunk", "a\n\nb\n", {"info": [r"^$"]}),
    ("no_trailing_newline", "x1\nx2", {"info": [r"x\d"]}),
    ("context_line_stripped", "   padded VULN   \n", {"critical": ["VULN"]}),
    ("no_ansi_strip", "\x1b[31mred\x1b[0m\n", {"info": [r"red", r"^\x1b"]}),
    ("no_alert_patterns", SCAN, {}),
    ("empty_pattern_list", SCAN, {"critical": []}),
    ("no_match", "clean\n", {"critical": ["VULNERABLE"]}),
    ("invalid_regex_loses_all", SCAN, {"critical": ["VULNERABLE", "(["], "info": ["Starting"]}),
    ("invalid_regex_first", SCAN, {"critical": ["(["], "info": ["Starting"]}),
    ("empty_stdout", "", {"critical": ["x"]}),
    ("crlf_embedded_cr", "carriage\rreturn VULN\n", {"critical": ["VULN"]}),
    ("unicode", "Fehler: Größe zu klein\n", {"high": ["größe", r"(\w+e)\b"]}),
    ("pattern_duplicates", "dup dup\n", {"low": ["dup", "dup"]}),
    ("same_pattern_two_severities", "x\n", {"low": ["x"], "high": ["x"]}),
    ("regex_special_literals", "a.b (c) [d]\n", {"info": [r"a\.b", r"\(c\)", r"\[d\]"]}),
]

alert_cases = []
for cid, stdout, patterns in ALERT_CASES:
    alert_cases.append(({"id": cid, "stdout": stdout, "alert_patterns": patterns}, run_alerts(stdout, patterns)))
write("alerts", alert_cases)


# ------------------------------------------------------------------ _infer_type / severity

INFER = [
    "", "0", "12", "007", "1.5", " 12 ", "12 ", "nan", "NaN", "-nan", "inf", "-inf", "+Inf", "infinity",
    "-Infinity", "infinit", "1_0", "1__0", "_1", "1_", "1_000.5", "1._5", "1.5_", "1e5", "1E5", "1e", "e5",
    "1e+5", "1e-5", "1e1_0", "1e_1", ".5", "5.", ".", "-.5", "+.5", "-", "+", "--1", "1-", "12abc", "abc",
    "1.5.2", "0x10", "1,5", "١٢", "۱۲", "١.٥", "²", "½", "①",
    "Ⅷ", "一", "１２", "１.５", "12\n", "\n12\n", "\x1c12\x1d", "1 2", " 12 ",
    "​12", "1e999", "-1e999", "123456789012345678901234567890", "-3", "+3", "true", "None", "NaN1",
    "in f", "infin", "nan_", "0_0", "0e0", "00.00", "١٢٣", "٣.٥", "²³", "1 ", "　1　",
]
infer_cases = [(v, output_parser._infer_type(v)) for v in INFER]
write("infer_type", infer_cases)

SEVERITIES = [
    "critical", "CRITICAL", "high", "High", "HIGH", "medium", "Medium", "warning", "WARNING", "warn", "Warn",
    "low", "LOW", "info", "Info", "INFO", " high ", "\thigh\n", "", " ", "bogus", "error", "severe",
    "informational", "med", "crit", "0", "warning ",
]
write("severity", [(v, coerce_alert_severity(v).value) for v in SEVERITIES])
