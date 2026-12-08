"""Generate tests/fixtures/parse_share/*.json from the unmodified Python share parser.

Run (from the repo's backend dir, isolated mode):
    cd /home/kali/bars/backend && python3 -I <this file>

Each output file is a JSON array of {"input": ..., "output": ...} cases. Inputs are
hand-written (RFC 5737 / RFC 1918 addresses, corp.local-style names), never real
engagement data. `parse.json` replays the pure routing half of
`Orchestrator._process_discovered_files` (substring routing); only commands where
that matches the Rust executable-name routing (F17) are listed.

Inputs that hit the Python bugs fixed in Rust (F31 smbmap single-tab columns, F32
showmount whitespace across a newline, F33 smbmap share rows after a `./` listing)
are not replayed here: tests/parse_share.rs holds hand-written expectations.
"""
import dataclasses
import enum
import json
import os
import re
import sys

sys.path.insert(0, "/home/kali/bars/backend")
from app.core.service_parser import strip_ansi  # noqa: E402
from app.core.share_parser import share_parser  # noqa: E402
from app.models.file import DiscoveredFile  # noqa: E402

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "parse_share")


def plain(o):
    """Dataclasses to dicts, enums to values, dicts keep insertion order."""
    if dataclasses.is_dataclass(o):
        return {f.name: plain(getattr(o, f.name)) for f in dataclasses.fields(o)}
    if isinstance(o, enum.Enum):
        return o.value
    if isinstance(o, dict):
        return {k: plain(v) for k, v in o.items()}
    if isinstance(o, (list, tuple)):
        return [plain(v) for v in o]
    return o


def write(name, cases):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, name + ".json"), "w") as f:
        json.dump([{"input": i, "output": plain(o)} for i, o in cases], f, indent=0, ensure_ascii=True)
        f.write("\n")
    print(name, len(cases))


# ------------------------------------------------------------------ sample outputs

SMBMAP_BASIC = (
    "[+] IP: 192.0.2.10:445\tName: dc01.corp.local\tStatus: Authenticated\n"
    "\tDisk                                                  \tPermissions\tComment\n"
    "\t----                                                  \t-----------\t-------\n"
    "\tADMIN$                                            \tNO ACCESS\tRemote Admin\n"
    "\tC$                                                \tNO ACCESS\tDefault share\n"
    "\tIPC$                                              \tREAD ONLY\tRemote IPC\n"
    "\tNETLOGON                                          \tREAD ONLY\tLogon server share \n"
    "\tSYSVOL                                            \tREAD ONLY\tLogon server share \n"
    "\tpublic                                            \tREAD, WRITE\n"
)

SMBMAP_SPACED = (
    "[+] IP: 192.168.1.1:445\tName: DC01  Status: Authenticated\n"
    "\tDisk                Permissions     Comment\n"
    "\t----                -----------     -------\n"
    "\tFile Server         READ ONLY       Corp files\n"
    "\ttest                READ, WRITE\n"
)

SMBMAP_MULTI = (
    "[+] IP: 10.0.0.1:445\tName: H1  Status: Authenticated\n"
    "\tDisk                Permissions     Comment\n"
    "\tShareA              READ ONLY\n"
    "\t./ShareA\n"
    "\tdr--r--r--     0 Sun Feb  8 18:18:02 2026\t.\n"
    "[+] IP: 10.0.0.2:445\tName: H2  Status: Authenticated\n"
    "\tDisk                Permissions     Comment\n"
    "\tShareB              READ ONLY\n"
)

SMBMAP_RECURSIVE = (
    "[*] Detected 1 hosts serving SMB\n"
    "[|] Checking for open ports...\n"
    "[+] IP: 198.51.100.7:445\tName: fs01.corp.local\tStatus: Authenticated\n"
    "    Disk                Permissions     Comment\n"
    "    ----                -----------     -------\n"
    "    IPC$                READ ONLY       Remote IPC\n"
    "    test                READ, WRITE\n"
    "    Public Docs         WRITE ONLY      Shared docs\n"
    "    Secret              NO ACCESS\n"
    "    ./IPC$\n"
    "    fr--r--r--                3 Sun Dec 31 19:03:58 1600\tInitShutdown\n"
    "    ./test\n"
    "    dr--r--r--                0 Sun Feb  8 18:18:02 2026\t.\n"
    "    dr--r--r--                0 Sun Feb  8 18:18:02 2026\t..\n"
    "    fr--r--r--                0 Sun Feb  8 00:28:11 2026\tempty.txt\n"
    "    fr--r--r--              120 Sun Feb  8 00:28:11 2026\tpasswords.txt\n"
    "    fw--w--w--               12 Sun Feb  8 00:28:11 2026\twritable.txt\n"
    "    fr--r--r--               77 Sun Feb  8 00:28:11 2026\t.hidden file.conf\n"
    "    dr--r--r--                0 Sun Feb  8 00:28:11 2026\tsub dir\n"
    "    ./test//sub dir\n"
    "    fr--r--r--             4096 Mon Mar  9 10:11:12 2026\tid_rsa\n"
    "    ./Public Docs//a/b\n"
    "    fr--r--r--             1500 Mon Mar  9 10:11:12 2026\tbackup.bak\n"
    "    ./test\n"
    "    fr--r--r--              300 Mon Mar  9 10:11:12 2026\tmore.txt\n"
)

NXC_FULL = (
    "SMB         203.0.113.5     445    DC01             [*] Windows Server 2019 Build 17763 x64 (name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "SMB         203.0.113.5     445    DC01             [+] corp.local\\svc_backup:Spring2026!\n"
    "SMB         203.0.113.5     445    DC01             [*] Enumerated shares\n"
    "SMB         203.0.113.5     445    DC01             Share           Permissions     Remark\n"
    "SMB         203.0.113.5     445    DC01             -----           -----------     ------\n"
    "SMB         203.0.113.5     445    DC01             ADMIN$                          Remote Admin\n"
    "SMB         203.0.113.5     445    DC01             C$                              Default share\n"
    "SMB         203.0.113.5     445    DC01             IPC$            READ            Remote IPC\n"
    "SMB         203.0.113.5     445    DC01             NETLOGON        READ            Logon server share \n"
    "SMB         203.0.113.5     445    DC01             Public          READ,WRITE      \n"
    "SMB         203.0.113.5     445    DC01             Shared Files    READ, WRITE     Team files\n"
    "SMB         203.0.113.5     445    DC01             Users           READ\n"
)

NXC_USERS_AFTER = (
    "SMB         10.0.0.5   445    DC01             [*] Windows Server 2019 (name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "SMB         10.0.0.5   445    DC01             [+] corp.local\\admin:Passw0rd!\n"
    "SMB         10.0.0.5   445    DC01             [*] Enumerated shares\n"
    "SMB         10.0.0.5   445    DC01             Share           Permissions     Remark\n"
    "SMB         10.0.0.5   445    DC01             -----           -----------     ------\n"
    "SMB         10.0.0.5   445    DC01             ADMIN$                          Remote Admin\n"
    "SMB         10.0.0.5   445    DC01             IPC$            READ            Remote IPC\n"
    "SMB         10.0.0.5   445    DC01             [*] Enumerated domain user(s)\n"
    "SMB         10.0.0.5   445    DC01             corp.local\\Administrator                  Built-in account\n"
    "SMB         10.0.0.5   445    DC01             corp.local\\krbtgt                         Key Distribution Center\n"
    "SMB         10.0.0.5   445    DC01             [+] Dumping password info for domain: CORP\n"
    "SMB         10.0.0.5   445    DC01             Minimum password length: 7\n"
)

NXC_MULTI = (
    "SMB  10.0.0.1 445  H1  [*] Enumerated shares\n"
    "SMB  10.0.0.1 445  H1  Share  Permissions  Remark\n"
    "SMB  10.0.0.1 445  H1  -----  -----------  ------\n"
    "SMB  10.0.0.1 445  H1  data   READ\n"
    "SMB  10.0.0.2 445  H2  [*] Enumerated shares\n"
    "SMB  10.0.0.2 445  H2  Share  Permissions  Remark\n"
    "SMB  10.0.0.2 445  H2  -----  -----------  ------\n"
    "SMB  10.0.0.2 445  H2  data   READ,WRITE\n"
)
NXC_COLORED = NXC_MULTI.replace("SMB ", "\x1b[1;34mSMB\x1b[0m")

NXC_COLORED_RW = (
    "\x1b[1mSMB\x1b[0m  192.168.1.5  445  HOST  [*] Enumerated shares\n"
    "\x1b[1mSMB\x1b[0m  192.168.1.5  445  HOST  Share           Permissions     Remark\n"
    "SMB  192.168.1.5  445  HOST  Data            READ, WRITE     data share\n"
)

# A host with no table of its own after another host's table: the section flag
# persists across hosts until a status line resets it.
NXC_MIXED = (
    "SMB  10.0.0.1 445  H1  Share  Permissions  Remark\n"
    "SMB  10.0.0.1 445  H1  data   READ\n"
    "WINRM  10.0.0.1 5985  H1  [+] corp.local\\u:p\n"
    "SMB  10.0.0.2 445  H2  loose line here\n"
    "NXC  10.0.0.3 445  H3  Share  Permissions  Remark\n"
    "SMB  10.0.0.3 445  H3  [-] corp.local\\u:p STATUS_LOGON_FAILURE\n"
    "SMB  10.0.0.3 445  H3  after   READ\n"
)

SMBCLIENT_L = (
    "\n"
    "\tSharename       Type      Comment\n"
    "\t---------       ----      -------\n"
    "\tADMIN$          Disk      Remote Admin\n"
    "\tC$              Disk      Default share\n"
    "\tIPC$            IPC       Remote IPC\n"
    "\tdocs            Disk      \n"
    "\tPrinter Queue   Printer   Office printer\n"
    "\tLocal Disk C prose line\n"
    "SMB1 disabled -- no workgroup available\n"
    "Reconnecting with SMB1 for workgroup listing.\n"
    "\n"
    "\tServer               Comment\n"
    "\t---------            -------\n"
    "\n"
    "\tWorkgroup            Master\n"
    "\t---------            -------\n"
)

ENUM4LINUX = (
    "Starting enum4linux v0.9.1 ( http://labs.portcullis.co.uk/application/enum4linux/ )\n"
    " ==================================( Target Information )==================================\n"
    "Target ........... 192.0.2.20\n"
    " ==========================( Share Enumeration on 192.0.2.20 )==========================\n"
    "\n"
    "\tSharename       Type      Comment\n"
    "\t---------       ----      -------\n"
    "\tADMIN$          Disk      Remote Admin\n"
    "\tbackup          Disk      Nightly backups\n"
    "\tIPC$            IPC       IPC Service (Samba 4.9.5)\n"
    "\n"
    "[+] Attempting to map shares on 192.0.2.20\n"
    "//192.0.2.20/ADMIN$\tMapping: DENIED, Listing: N/A\n"
    "//192.0.2.20/backup\tMapping: OK, Listing: OK\n"
)

SHOWMOUNT = (
    "Export list for 192.0.2.30:\n"
    "/home        *\n"
    "/backup      198.51.100.0/24\n"
    "/nfs/public  (everyone)\n"
    "/srv/solo\n"
)

SHOWMOUNT_NEXT_LINE = (
    "Export list for 10.0.0.9:\n"
    "/data\n"
    "/more   *\n"
    "noise line\n"
    "/tail\n"
)

SMBCLIENT_LS = (
    "  .                                   D        0  Mon Jan 20 10:00:00 2025\n"
    "  ..                                  D        0  Mon Jan 20 10:00:00 2025\n"
    "  Documents                           D        0  Mon Jan 20 10:00:00 2025\n"
    "  my document.txt                     A      123  Mon Jan 20 10:00:00 2025\n"
    "  passwords.txt                       A      123  Mon Jan 20 10:00:00 2025\n"
    "  .hiddenfile                        AH       45  Tue Jan 21 11:02:03 2025\n"
    "  boot.sys                          ASHR    8192  Wed Jan 22 12:00:00 2025\n"
    "  readonly.cfg                       AR        9  Wed Jan 22 12:00:00 2025\n"
    "\n"
    "\t\t12345 blocks of size 4096. 6789 blocks available\n"
    "smb: \\> \n"
)

LS_LISTING = (
    "total 24\n"
    "drwxr-xr-x  2 user group   4096 Jan 20 10:00 Documents\n"
    "-rw-r--r--  1 user group    123 Jan 20 10:00 passwords.txt\n"
    "-rwx------  1 root root       0 Feb  3 23:59 .hidden\n"
    "lrwxrwxrwx  1 root root      11 Feb  3 2025 link name -> /etc/passwd\n"
    "crw-rw----  1 root tty     4096 Mar 10 08:00 tty0\n"
    "prw-r--r--  1 root root       0 Mar 10 08:00 fifo\n"
    "srwxr-xr-x  1 root root       0 Mar 10 08:00 sock\n"
    "-rw-------  1 root root    2048 Mar 10 08:00 id_rsa\n"
    "-r--r--r--  1 root root      12 Mar 10 08:00 SAM\n"
    "drwx------  3 root root    4096 Mar 10 08:00 .\n"
    "drwx------  3 root root    4096 Mar 10 08:00 ..\n"
    "--w--w--w-  1 root root      12 Mar 10 08:00 writeonly.txt\n"
    "-rw-r--r--. 1 user group     123 Jan 20 10:00 selinux.txt\n"
    "drwxr-xr-x+ 2 user group    4096 Jan 20 10:00 acl_dir\n"
    "-rw-r--r--@ 1 user group      99 Jan 20 10:00 xattr.txt\n"
)

FTP_LISTING = (
    "227 Entering Passive Mode (192,0,2,40,200,10).\n"
    "150 Here comes the directory listing.\n"
    "drwxr-xr-x    2 ftp      ftp          4096 Jan 20 10:00 pub\n"
    "-rw-r--r--    1 ftp      ftp           512 Jan 20 10:00 readme.txt\n"
    "-rw-r--r--    1 ftp      ftp          1024 Jan 20 10:00 db backup.sql\n"
    "226 Directory send OK.\n"
)

LS_ACL = (
    "drwxr-xr-x+  2 user group   4096 Jan 20 10:00 acl_dir\n"
    "-rw-r--r--.  1 user group    123 Jan 20 10:00 selinux.txt\n"
    "-rw-r--r--   1 user group     5 Jan 20 10:00 plain.txt\n"
)

SMBMAP_WRITABLE = (
    "    ./test\n"
    "    dw--w--w--                0 Sun Feb  8 18:18:02 2026\t.\n"
    "    fw--w--w--               12 Sun Feb  8 00:28:11 2026\twritable.txt\n"
    "    fr--r--r--                0 Sun Feb  8 00:28:11 2026\tro.txt\n"
)

# ------------------------------------------------------------------ detect_tool

DETECT_INPUTS = [
    "",
    "nothing recognisable here\n",
    "[+] IP: 192.0.2.10:445\tName: dc01\tStatus: Authenticated\n",
    "    Disk                Permissions     Comment\n",
    "Disk\x1cPermissions\x1cComment\n",  # Python \s matches \x1c
    "[+]\x1cIP:\x1c192.0.2.10:445\n",
    "SMB  192.0.2.5 445  HOST  [*] Enumerated shares\n",
    "NXC  192.0.2.5 445  HOST  [*] hello\n",
    "smb  192.0.2.5 445  host  lowercase\n",
    "CrackMapExec 5.4 started\n",
    "$ nxc smb 192.0.2.5 --shares\n",
    "enum4linux -a 192.0.2.20\n",
    "\tSharename       Type      Comment\n",
    "[+] Enumerating users\n",
    "  notes.txt                           A       45  Mon Jan 20 10:00:00 2025\n",
    "smb: \\> ls\n",
    "smb:\\\\> ls\n",
    "Export list for 192.0.2.30:\n",
    "/home        *\n",
    "/path foo bar\n",
    "drwxr-xr-x    2 ftp      ftp          4096 Jan 20 10:00 pub\n",
    "-rw-r--r--    1 ftp      ftp          4096 Jan 20 10:00 pub\n",
    "total 24\nsomething else\n",
    "total   8\n",
    "d---------\n",
    # ordering: smbmap before netexec, netexec before enum4linux and so on
    SMBMAP_BASIC + NXC_FULL,
    NXC_FULL + ENUM4LINUX,
    ENUM4LINUX + SMBCLIENT_LS,
    SMBCLIENT_LS + SHOWMOUNT,
    SHOWMOUNT + LS_LISTING,
    # colored output is not stripped by detect_tool itself
    NXC_COLORED,
    "\x1b[1;34mSMB\x1b[0m  10.0.0.1 445  H1  data   READ\n",
    SMBCLIENT_L,
    ENUM4LINUX,
    SHOWMOUNT,
    LS_LISTING,
    FTP_LISTING,
    SMBMAP_RECURSIVE,
]
write("detect_tool", [({"output": o}, share_parser.detect_tool(o)) for o in DETECT_INPUTS])

# ------------------------------------------------------------------ parse_shares

SHARE_INPUTS = [
    # (output, tool, host_ip)
    (SMBMAP_SPACED, None, "192.168.1.1"),
    (SMBMAP_MULTI, None, ""),
    (SMBMAP_MULTI, "smbmap", "10.0.0.1"),
    (SMBMAP_RECURSIVE, None, ""),
    (SMBMAP_RECURSIVE.replace("\n", "\r\n"), None, ""),
    (SMBMAP_BASIC.replace("\t", "   "), None, ""),
    ("[+] IP: 192.0.2.10:445\tName: dc01\n\tDisk  Permissions  Comment\n\tODD NAME  with comment only\n\tx\n\n\t  \n\tlast  WRITE\n", "smbmap", ""),
    ("[+] IP: 192.0.2.10:445\n\tDisk  Permissions  Comment\n\tshare  READ ONLY  c1  c2\n", "smbmap", ""),
    ("[+] IP: 192.0.2.11:445  Name:\n\tDisk  Permissions  Comment\n\tshare  READ\n", "smbmap", ""),
    ("    Disk\x1cPermissions\x1cComment\n    s1  READ\n", "smbmap", "192.0.2.1"),
    ("    share  READ\n", "smbmap", ""),  # no header: nothing
    (NXC_FULL, None, ""),
    (NXC_FULL, "netexec", "203.0.113.5"),
    (NXC_USERS_AFTER, "netexec", ""),
    (NXC_USERS_AFTER, None, ""),
    (NXC_MULTI, None, "10.0.0.1"),
    (NXC_COLORED, None, "10.0.0.1"),
    (NXC_COLORED_RW, None, ""),
    (NXC_MIXED, "netexec", ""),
    (NXC_FULL.replace("\n", "\r\n"), None, ""),
    ("SMB  192.0.2.5 445  HOST  Share  Permissions  Remark\nSMB  192.0.2.5 445  HOST  share  UNKNOWN  odd\n", "netexec", ""),
    ("SMB  192.0.2.5 445  HOST  Share  Permissions  Remark\nSMB  192.0.2.5 445  HOST  Share   -----\nSMB  192.0.2.5 445  HOST  -----  -----\nSMB  192.0.2.5 445  HOST  \n", "netexec", ""),
    (SMBCLIENT_L, None, "192.0.2.50"),
    (SMBCLIENT_L, "smbclient", ""),
    (ENUM4LINUX, None, "192.0.2.20"),
    (ENUM4LINUX, "enum4linux", ""),
    (SHOWMOUNT, None, ""),
    (SHOWMOUNT, "showmount", "192.0.2.99"),
    ("/exports/one   *\n/exports/two\n", "showmount", ""),
    ("Export list for 192.0.2.30:\n/home\t*(rw,sync)  \n", "showmount", ""),
    (SHOWMOUNT.replace("\n", "\r\n"), "showmount", ""),
    (LS_LISTING, "ftp", "192.0.2.1"),
    (FTP_LISTING, None, "192.0.2.1"),
    (NXC_FULL, "nonsense", "192.0.2.1"),
    (NXC_FULL, "", ""),
    ("", None, "192.0.2.1"),
    ("\x1b[32m[+] IP: 192.0.2.10:445\tName: dc01\x1b[0m\n\x1b[1m\tDisk  Permissions  Comment\x1b[0m\n\ttest  READ, WRITE\n", None, ""),
]
write(
    "parse_shares",
    [
        ({"output": o, "tool": t, "host_ip": h}, share_parser.parse_shares(o, tool=t, host_ip=h))
        for o, t, h in SHARE_INPUTS
    ],
)

# ------------------------------------------------------------------ parse_files

FILE_INPUTS = [
    (SMBCLIENT_LS, "smbclient"),
    (SMBCLIENT_LS, None),
    (SMBCLIENT_LS.replace("\n", "\r\n"), "smbclient"),
    ("  a  b.txt                            A       10  Mon Jan 20 10:00:00 2025\n  c.txt A 5 Mon Jan 20 10:00:00 2025\n", "smbclient"),
    (LS_LISTING, "ftp"),
    (LS_LISTING, "nfs"),
    (LS_LISTING, None),
    (LS_LISTING, "smbmap"),
    (LS_LISTING, "unknown"),
    (LS_LISTING.replace("\n", "\r\n"), "ftp"),
    (FTP_LISTING, None),
    (LS_ACL, "nfs"),
    (LS_ACL, None),
    ("drwxr-xr-x  2 user group   4096 Jan 20 10:00 \n-rw-r--r--  1 user group    7 Jan 20 10:00    padded name   \n", "ftp"),
    ("\x1b[34mdrwxr-xr-x  2 user group   4096 Jan 20 10:00 Documents\x1b[0m\n", "ftp"),
    ("nothing to see\n", "ftp"),
    ("", None),
    (NXC_FULL, None),
]
write(
    "parse_files",
    [({"output": o, "tool": t}, share_parser.parse_files(o, share_name="x", tool=t)) for o, t in FILE_INPUTS],
)

# ------------------------------------------------------------------ parse_smbmap_files

SMBMAP_FILE_INPUTS = [
    SMBMAP_WRITABLE,
    SMBMAP_RECURSIVE,
    SMBMAP_RECURSIVE.replace("\n", "\r\n"),
    SMBMAP_MULTI,
    "fr--r--r--  1 Sun Feb  8 00:28:11 2026\torphan.txt\n./late\nfr--r--r--  1 Sun Feb  8 00:28:11 2026\tkept.txt\n",
    "./a/b\nfr--r--r--  7 Sun Feb  8 00:28:11 2026\tx\n./a/b//c//d\nfr--r--r--  8 Sun Feb  8 00:28:11 2026\ty\n",
    "./empty share\n",
    "./s\n l--r--r--  7 Sun Feb  8 00:28:11 2026\tlinkish\n -r--r--r--  7 Sun Feb  8 00:28:11 2026\twrong first char\n",
    "./s\nfr--r--r--  7 Sun Feb  8 00:28:11 2026\t  padded name  \nfr--r--r--  7 Sun Feb  8 00:28:11 2026\t \n",
    "    ./s\n    f---------  5 Sun Feb  8 00:28:11 2026\tnoperm\n    drwxrwxrwx  0 Sun Feb  8 00:28:11 2026\tfull\n",
    "\x1b[1m./s\x1b[0m\nfr--r--r--  7 Sun Feb  8 00:28:11 2026\tcolored\n",
    "./s\nfr--r--r--\x1c7\x1cSun Feb  8 00:28:11 2026\tctl-sep\n",
    "",
]
write("parse_smbmap_files", [({"output": o}, share_parser.parse_smbmap_files(o)) for o in SMBMAP_FILE_INPUTS])

# ------------------------------------------------------------------ to_discovered_file_data

TDF_INPUTS = [
    (SMBCLIENT_LS, "smbclient", "data", "/"),
    (LS_LISTING, "ftp", "UNKNOWN", "/"),
    (LS_ACL, "nfs", "export", "/sub"),
    (FTP_LISTING, None, "pub", "/"),
]
cases = []
for out, tool, share, path in TDF_INPUTS:
    entries = share_parser.parse_files(out, tool=tool)
    cases.append(
        (
            {"output": out, "tool": tool, "share_name": share, "path": path},
            [share_parser.to_discovered_file_data(e, share, path=path) for e in entries],
        )
    )
for share, files in share_parser.parse_smbmap_files(SMBMAP_RECURSIVE).items():
    cases.append(
        (
            {"output": SMBMAP_RECURSIVE, "tool": "smbmap_files", "share_name": share, "path": "/"},
            [share_parser.to_discovered_file_data(e, share, path="/") for e in files],
        )
    )
write("to_discovered_file_data", cases)

# ------------------------------------------------------------------ is_interesting_file

NAMES = [
    "passwords.txt", "PASSWD", "my_credentials.xlsx", "client_secret.json", "monkey.png",
    "app.conf", "web.config", "settings.INI", "x.cfg", "pom.xml", "ci.yaml", "ci.yml",
    "old.bak", "site.backup", "file.old", "file.orig",
    "app.db", "data.sqlite", "dump.sql", "legacy.MDB",
    "id_rsa", "id_dsa.pub", "id_ecdsa", "server.pem", "tls.crt", "ca.cer", "tls.key",
    "sam", "SYSTEM", "ntds.dit", "Security", "system.txt", "sam.bak",
    "readme.txt", "", "ADMIN$", "NETLOGON", "SYSVOL", "KEYS", "docs",
    "Céline.CONF", "İ.yml", "STRASSE.xml",
]
write(
    "is_interesting_file",
    [({"name": n}, list(DiscoveredFile.is_interesting_file(n))) for n in NAMES],
)

# ------------------------------------------------------------------ parse (routing replica)

SHARE_TOOLS = ["smbmap", "nxc", "netexec", "crackmapexec", "showmount", "enum4linux"]


def replay_parse(command, output):
    """Pure part of Orchestrator._process_discovered_files (substring routing)."""
    stdout = strip_ansi(output)
    cl = command.lower()
    is_share = any(t in cl for t in SHARE_TOOLS)
    smbc_share = "smbclient" in cl and "-l" in cl
    smbc_file = "smbclient" in cl and not smbc_share
    if smbc_share:
        is_share = True
    recursive = "smbmap" in cl and ("-r" in cl or "--depth" in cl)
    is_file = smbc_file or any(t in cl for t in ["ls", "ftp", "dir"])
    res = {"tool": share_parser.detect_tool(stdout), "shares": [], "files_by_share": {}, "files": []}
    if is_share:
        res["shares"] = share_parser.parse_shares(stdout, tool=res["tool"], host_ip="")
    if recursive:
        res["files_by_share"] = share_parser.parse_smbmap_files(stdout)
    elif is_file and not is_share:
        res["files"] = share_parser.parse_files(stdout, tool=res["tool"])
    return res


PARSE_INPUTS = [
    ("smbmap -H 198.51.100.7 -u guest -R", SMBMAP_RECURSIVE),
    ("smbmap -H 198.51.100.7 -r test", SMBMAP_RECURSIVE),
    ("smbmap -H 198.51.100.7 --depth 3", SMBMAP_RECURSIVE),
    ("nxc smb 203.0.113.5 -u u -p p --shares", NXC_FULL),
    ("netexec smb 10.0.0.0/30 --shares", NXC_COLORED),
    ("crackmapexec smb 203.0.113.5 --shares", NXC_FULL),
    ("sudo proxychains4 nxc smb 203.0.113.5 --shares", NXC_FULL),
    ("showmount -e 192.0.2.30", SHOWMOUNT),
    ("enum4linux -S 192.0.2.20", ENUM4LINUX),
    ("smbclient -L //192.0.2.50 -N", SMBCLIENT_L),
    ("smbclient -L 192.0.2.50 -N", SMBCLIENT_L),
    ("smbclient //192.0.2.50/data -N -c ls", SMBCLIENT_LS),
    ("smbclient //192.0.2.50/data -N -c 'recurse; ls'", SMBCLIENT_LS),
    ("ls -la /mnt/share", LS_LISTING),
    ("ftp -n 192.0.2.40", FTP_LISTING),
    ("nmap -sV 192.0.2.40", LS_LISTING),
    ("whoami", ""),
]
write("parse", [({"command": c, "output": o}, replay_parse(c, o)) for c, o in PARSE_INPUTS])
