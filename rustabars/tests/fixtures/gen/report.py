"""Golden generator for src/report.rs.

Run from rustabars/:  python3 -I tests/fixtures/gen/report.py

Seeds an in-memory SQLAlchemy database from a synthetic case (declared below as
plain data) and runs the unmodified Python `generate_report` endpoint function
against it. Writes tests/fixtures/report/<case>.json as {"input": case, "output":
markdown}. The Rust test seeds its own database from the same `input` and
compares against `output` after applying the documented F26 adjustments.
Only synthetic data (10.0.0.x, corp.local) is used.
"""
import asyncio
import json
import os
import sys
import tempfile
from datetime import datetime
from pathlib import Path

BACKEND = "/home/kali/bars/backend"
OUT_DIR = Path(__file__).resolve().parent.parent / "report"
FIXED_NOW = datetime(2026, 1, 15, 12, 0, 0)

# Keep the app away from the real database, storage and node id file.
_tmp = tempfile.mkdtemp(prefix="report-gen-")
os.environ["DATABASE_URL"] = f"sqlite+aiosqlite:///{_tmp}/gen.db"
os.environ["REPORTS_PATH"] = f"{_tmp}/reports"
os.environ["STORAGE_PATH"] = f"{_tmp}/storage"
os.environ["NODE_ID"] = "report-gen"
os.makedirs(os.environ["REPORTS_PATH"])
sys.path.insert(0, BACKEND)

from sqlalchemy.ext.asyncio import async_sessionmaker, create_async_engine  # noqa: E402

import app.models  # noqa: E402,F401
from app.api import reports  # noqa: E402
from app.database import Base  # noqa: E402
from app.models.checklist import ChecklistGroup, ChecklistItem  # noqa: E402
from app.models.evidence import Evidence  # noqa: E402
from app.models.execution import Execution, ExecutionStatus  # noqa: E402
from app.models.finding import Finding, FindingSeverity, FindingStatus  # noqa: E402
from app.models.host import Host, Service  # noqa: E402
from app.models.project import Project, ProjectStatus  # noqa: E402

reports.utcnow = lambda: FIXED_NOW  # the Generated line becomes deterministic


def ts(s):
    return datetime.strptime(s, "%Y-%m-%d %H:%M:%S") if s else None


LONG_CMD = "nmap -sV -sC -p- --min-rate 5000 -oA /tmp/scan-corp-local 10.0.0.1 10.0.0.2"
CMD_50 = "nmap -sV -p 1-1000 --open -T4 10.0.0.1 -oN out.txt"  # exactly 50 chars
assert len(CMD_50) == 50 and len(LONG_CMD) > 50, len(CMD_50)

MIXED = {
    "project": {
        "name": "Corp Internal / Q1 2026",
        "status": "active",
        "created_at": "2026-01-05 09:30:00",
        "scope": {
            "ips": ["10.0.0.1", "10.0.0.2"],
            "cidrs": ["10.0.0.0/24"],
            "fqdns": ["corp.local"],
            "exclusions": ["10.0.0.250"],
        },
    },
    # host key = list index; ids are assigned in this order starting at 1
    "hosts": [
        {"ip_address": "10.0.0.1", "hostname": "dc01", "fqdn": "dc01.corp.local",
         "os_info": "Windows Server 2019", "status": "up"},
        {"ip_address": "10.0.0.2", "status": "unknown"},
        {"ip_address": "10.0.0.3", "hostname": "gone", "status": "up", "deleted": True},
        {"ip_address": "10.0.0.4", "hostname": "web01", "os_info": "Ubuntu 22.04", "status": "up"},
        {"fqdn": "files.corp.local", "status": "down"},
    ],
    "services": [
        {"host": 0, "port": 445, "protocol": "tcp", "name": "microsoft-ds", "version": "Windows Server 2019"},
        {"host": 0, "port": 88, "protocol": "tcp", "name": "kerberos-sec"},
        {"host": 0, "port": 389, "protocol": "tcp", "name": "ldap", "version": "AD LDAP"},
        {"host": 0, "port": 53, "protocol": "udp"},
        {"host": 2, "port": 22, "protocol": "tcp", "name": "ssh", "version": "OpenSSH 8.9"},
        {"host": 3, "port": 443, "protocol": "tcp", "name": "https", "version": "nginx 1.18"},
    ],
    # finding key = list index
    "findings": [
        {"title": "SMB Signing Not Required", "severity": "medium", "status": "confirmed", "host": 0,
         "cvss_score": 5.3, "cwe": "CWE-300", "description": "SMB signing is not enforced on the host.",
         "remediation": "Enable and require SMB signing via Group Policy.",
         "references": ["https://example.com/smb-signing", "MS-SMB2"]},
        {"title": "Directory Listing Enabled", "severity": "medium", "status": "open", "host": 3,
         "cvss_score": 0.0, "description": "The web root lists directory contents."},
        {"title": "cleartext HTTP login", "severity": "medium", "status": "open", "host": None},
        {"title": "SQL Injection in Login Form", "severity": "critical", "status": "confirmed", "host": 3,
         "cvss_score": 9.8, "cwe": "CWE-89", "cve": "CVE-2024-0001", "occurrences": 3,
         "description": "The username parameter is concatenated into a SQL query.",
         "evidence_text": "\n  GET /login?user=' OR 1=1-- HTTP/1.1\n  Host: web01\n\n",
         "remediation": "Use parameterised queries."},
        {"title": "Anonymous FTP Access", "severity": "high", "status": "open", "host": 2,
         "cvss_score": 7.5, "description": "Host removed from the report, finding stays."},
        {"title": "Weak Password Policy", "severity": "high", "status": "remediated", "host": 0,
         "cvss_score": 8.0, "cve": "CVE-2023-9999", "occurrences": 1},
        {"title": "TLS 1.0 Enabled", "severity": "low", "status": "accepted", "host": 3, "cvss_score": 10.0},
        {"title": "Server Banner Disclosure", "severity": "info", "status": "open", "host": 3,
         "description": "Banner shows nginx version.", "references": []},
        {"title": "Noisy scanner artefact", "severity": "high", "status": "false_positive", "host": 0},
        {"title": "Deleted finding", "severity": "critical", "status": "open", "host": 0, "deleted": True},
    ],
    "evidence": [
        {"finding": 3, "kind": "screenshot", "caption": "Login bypass", "local_path": "/data/ev/shot1.png",
         "filename": "shot1.png"},
        {"finding": 3, "kind": "screenshot", "local_path": "/data/ev/shot2.png", "filename": "shot2.png"},
        {"finding": 3, "kind": "output_excerpt", "caption": "sqlmap output",
         "content": "\n[INFO] parameter 'user' is vulnerable\n"},
        {"finding": 3, "kind": "text", "content": "x" * 2500},
        {"finding": 3, "kind": "file", "caption": "Full dump", "filename": "dump.txt"},
        {"finding": 3, "kind": "file", "filename": "notes.txt"},
        {"finding": 3, "kind": "file"},
        {"finding": 3, "kind": "file", "caption": "Deleted evidence", "filename": "old.txt", "deleted": True},
        {"finding": 0, "kind": "screenshot", "caption": "No local path", "filename": "ghost.png",
         "content": "text wins when local_path is missing"},
        {"finding": 8, "kind": "file", "caption": "Belongs to false positive", "filename": "fp.txt"},
        {"finding": None, "kind": "file", "caption": "Orphan", "filename": "orphan.txt"},
    ],
    "executions": [
        {"host": 0, "command": "nmap -sV 10.0.0.1", "version": 1, "status": "completed", "exit_code": 0,
         "created_at": "2026-01-10 10:00:00"},
        {"host": 0, "command": LONG_CMD, "version": 2, "status": "completed", "exit_code": 0,
         "created_at": "2026-01-08 08:00:00",
         "alerts": [{"matched_text": "Password: hunter2", "severity": "critical"}, {"severity": "info"}]},
        {"host": 0, "command": "smbclient -L //10.0.0.1", "version": 1, "status": "failed", "exit_code": 1,
         "created_at": "2026-01-09 09:00:00"},
        {"host": 0, "command": "nmap -p 445 10.0.0.1", "version": 1, "status": "completed", "exit_code": 2,
         "created_at": "2026-01-11 11:00:00"},
        {"host": 0, "command": "ping -c 1 10.0.0.1", "version": 3, "status": "cancelled",
         "created_at": "2026-01-12 12:00:00"},
        {"host": 0, "command": CMD_50, "version": 1, "status": "completed", "exit_code": 0,
         "created_at": "2026-01-13 13:00:00"},
        {"host": 0, "command": "rm-me deleted run", "version": 1, "status": "completed", "exit_code": 0,
         "created_at": "2026-01-14 14:00:00", "deleted": True,
         "alerts": [{"matched_text": "from a deleted run"}]},
        {"host": 2, "command": "nmap 10.0.0.3", "version": 1, "status": "completed", "exit_code": 0,
         "created_at": "2026-01-10 10:00:00"},
        {"host": 3, "command": "whatweb 10.0.0.4", "version": 1, "status": "running",
         "created_at": "2026-01-10 10:30:00"},
        {"host": None, "command": "global command without host", "version": 1, "status": "completed",
         "exit_code": 0, "created_at": "2026-01-10 11:00:00"},
    ],
}

EMPTY = {
    "project": {"name": "Empty Engagement", "status": "planning", "created_at": "2026-02-01 08:00:00",
                "scope": {"ips": [], "cidrs": [], "fqdns": [], "hostnames": [], "exclusions": []}},
    "hosts": [{"ip_address": "10.0.0.9", "status": "up"}],
    "services": [],
    "findings": [{"title": "Only a false positive", "severity": "high", "status": "false_positive", "host": 0}],
    "evidence": [],
    "executions": [],
}

# One finding only: the "identified **1** findings" wording, no critical/high clause.
SINGLE = {
    "project": {"name": "Single Finding", "status": "completed", "created_at": "2026-03-02 00:00:00",
                "scope": {"hostnames": ["web01"]}},
    "hosts": [],
    "services": [],
    "findings": [{"title": "Missing HSTS Header", "severity": "low", "status": "open", "host": None}],
    "evidence": [],
    "executions": [],
}

CASES = {"mixed": MIXED, "empty": EMPTY, "single": SINGLE}


async def render(case):
    engine = create_async_engine(os.environ["DATABASE_URL"])
    async with engine.begin() as conn:
        await conn.run_sync(Base.metadata.drop_all)
        await conn.run_sync(Base.metadata.create_all)
    maker = async_sessionmaker(engine, expire_on_commit=False)
    async with maker() as db:
        p = case["project"]
        proj = Project(name=p["name"], status=ProjectStatus(p["status"]), scope=p["scope"],
                       created_at=ts(p["created_at"]))
        db.add(proj)
        await db.flush()
        group = ChecklistGroup(project_id=proj.id, name="Group")
        db.add(group)
        await db.flush()
        item = ChecklistItem(group_id=group.id, name="Item", command_template="true")
        db.add(item)
        await db.flush()

        hosts = []
        for h in case["hosts"]:
            row = Host(project_id=proj.id, ip_address=h.get("ip_address"), hostname=h.get("hostname"),
                       fqdn=h.get("fqdn"), os_info=h.get("os_info"), status=h["status"],
                       deleted_at=FIXED_NOW if h.get("deleted") else None)
            db.add(row)
            await db.flush()
            hosts.append(row)
        for s in case["services"]:
            db.add(Service(host_id=hosts[s["host"]].id, port=s["port"], protocol=s["protocol"],
                           name=s.get("name"), version=s.get("version")))
        findings = []
        for f in case["findings"]:
            row = Finding(
                project_id=proj.id, title=f["title"], severity=FindingSeverity(f["severity"]),
                status=FindingStatus(f["status"]), host_id=hosts[f["host"]].id if f["host"] is not None else None,
                cvss_score=f.get("cvss_score"), cwe=f.get("cwe"), cve=f.get("cve"),
                description=f.get("description"), evidence_text=f.get("evidence_text"),
                remediation=f.get("remediation"), references=f.get("references", []),
                occurrences=f.get("occurrences", 1), deleted_at=FIXED_NOW if f.get("deleted") else None)
            db.add(row)
            await db.flush()
            findings.append(row)
        for e in case["evidence"]:
            db.add(Evidence(
                project_id=proj.id, finding_id=findings[e["finding"]].id if e["finding"] is not None else None,
                kind=e["kind"], caption=e.get("caption"), local_path=e.get("local_path"),
                content=e.get("content"), filename=e.get("filename"),
                deleted_at=FIXED_NOW if e.get("deleted") else None))
        for x in case["executions"]:
            db.add(Execution(
                item_id=item.id, host_id=hosts[x["host"]].id if x["host"] is not None else None,
                command=x["command"], version=x["version"], status=ExecutionStatus(x["status"]),
                exit_code=x.get("exit_code"), created_at=ts(x["created_at"]),
                alerts_triggered=x.get("alerts", []), deleted_at=FIXED_NOW if x.get("deleted") else None))
        await db.commit()
        pid = proj.id

    async with maker() as db:
        resp = await reports.generate_report(project_id=pid, format="markdown", include_logs=True,
                                             include_files=True, db=db, current_user=None)
    await engine.dispose()
    return Path(resp.path).read_text()


def main():
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    for name, case in CASES.items():
        out = asyncio.run(render(case))
        (OUT_DIR / f"{name}.json").write_text(
            json.dumps({"input": case, "output": out}, indent=2, ensure_ascii=False) + "\n")
        print(name, len(out))


if __name__ == "__main__":
    main()
