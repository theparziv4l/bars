"""Generate tests/fixtures/parse_service/*.json from the unmodified Python.

Run (from the repo's backend dir, isolated mode):
    cd /home/kali/bars/backend && python3 -I <this file>

Each output file is a JSON array of {"input": ..., "output": ...} cases. Every
input is hand-written (RFC 5737 / RFC 1918 addresses, corp.local-style names).
"""
import ipaddress
import json
import os
import re
import sys
from dataclasses import asdict

sys.path.insert(0, "/home/kali/bars/backend")
from app.core.orchestrator import (  # noqa: E402
    _merge_duplicate_services,
    _should_update_service_name,
)
from app.core.service_parser import (  # noqa: E402
    ServiceInfo,
    _command_executables,
    service_parser,
)

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "parse_service")


def write(name, cases):
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, name + ".json"), "w") as f:
        json.dump([{"input": i, "output": o} for i, o in cases], f, indent=0, ensure_ascii=True)
        f.write("\n")
    print(name, len(cases))


def parse_dict(command, output, default_ip=None):
    r = service_parser.parse(command, output, default_ip)
    return {
        "hosts": {ip: asdict(h) for ip, h in r.hosts.items()},
        "services": {ip: [asdict(s) for s in lst] for ip, lst in r.services.items()},
    }


# ---------------------------------------------------------------- nmap
NMAP_FULL = """\
Starting Nmap 7.94 ( https://nmap.org ) at 2026-12-08 10:00 UTC
Nmap scan report for dc01.corp.local (10.0.0.5)
Host is up (0.0010s latency).
Not shown: 995 closed tcp ports (reset)
PORT     STATE    SERVICE       VERSION
53/tcp   open     domain        Simple DNS Plus
80/tcp   open     http          Microsoft IIS httpd 10.0
| http-title: IIS Windows Server
|_Requested resource was /iisstart.htm
88/tcp   open     kerberos-sec  Microsoft Windows Kerberos (server time: 2026-12-08 10:00:12Z)
135/tcp  filtered msrpc
139/tcp  closed   netbios-ssn
445/tcp  open     microsoft-ds?
| smb2-security-mode:
|   3:1:1:
|_    Message signing enabled and required
| smb-os-discovery:
|   OS: Windows Server 2019 Standard 17763 (Windows Server 2019 Standard 6.3)
|   Computer name: DC01
|_  Domain name: corp.local
3389/tcp open     ms-wbt-server Microsoft Terminal Services
MAC Address: 00:11:22:33:44:55 (VMware)
Device type: general purpose
Running: Microsoft Windows 2019
OS details: Microsoft Windows Server 2019
Service Info: Host: DC01; OS: Windows; CPE: cpe:/o:microsoft:windows

Nmap scan report for web01.corp.local (10.0.0.6)
Host is up (0.0020s latency).
PORT    STATE SERVICE VERSION
22/tcp  open  ssh     OpenSSH 8.9p1 Ubuntu 3ubuntu0.1 (Ubuntu Linux; protocol 2.0)
| ssh-hostkey:
|   256 aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99 (ECDSA)
|_  256 99:88:77:66:55:44:33:22:11:00:ff:ee:dd:cc:bb:aa (ED25519)
80/tcp  open  http    nginx 1.18.0
|_http-title: Welcome
Service Info: OS: Linux; CPE: cpe:/o:linux:linux_kernel

Nmap scan report for 10.0.0.7
Host is up.
All 1000 scanned ports on 10.0.0.7 are in ignored states.

Nmap done: 3 IP addresses (3 hosts up) scanned in 12.34 seconds
"""

NMAP_IPV6 = """\
Nmap scan report for 2001:db8::1
Host is up (0.00050s latency).
PORT   STATE SERVICE
22/tcp open  ssh
Nmap scan report for fileserver.corp.local (2001:db8::2)
80/tcp open  http Apache httpd 2.4.41 ((Ubuntu))
Nmap scan report for fe80::1
443/tcp open https
"""

NMAP_STATES = """\
Nmap scan report for 192.0.2.4
22/tcp open ssh
23/tcp closed telnet
80/tcp filtered http
"""

NMAP_UDP = """\
Nmap scan report for 192.0.2.4
68/udp open|filtered dhcpc
161/udp open|filtered snmp
9999/tcp open
53/udp open domain
500/udp closed|filtered isakmp
"""

NMAP_HOSTNAME_ONLY = "Nmap scan report for dc01.corp.local\n22/tcp open ssh\n"
NMAP_HOSTNAME_ONLY_TWO = (
    "Nmap scan report for dc01.corp.local\n22/tcp open ssh\n"
    "Nmap scan report for web01.corp.local\n80/tcp open http\n"
)
NMAP_DEAD_HEX = "Nmap scan report for dead.corp.local\n22/tcp open ssh\n"

NMAP_OS = """\
Nmap scan report for 198.51.100.10
445/tcp open microsoft-ds
Service Info: OS: Windows; CPE: cpe:/o:microsoft:windows
OS details: Microsoft Windows Server 2016
"""

NMAP_OS_SERVICE_INFO_FIRST = """\
Nmap scan report for 198.51.100.11
445/tcp open microsoft-ds
OS details: Microsoft Windows 10
Service Info: OS: Linux; CPE: cpe:/o:linux:linux_kernel
"""

NMAP_OS_LOWER = """\
Nmap scan report for 198.51.100.12
22/tcp open ssh
service info: host: web01; os: Linux ; cpe: x
"""

NMAP_OS_TRAILING_SPACE = """\
Nmap scan report for 198.51.100.13
22/tcp open ssh
Service Info: OS: Windows ; CPE: cpe:/o:microsoft:windows
"""

NMAP_OS_TWO_DETAILS = """\
Nmap scan report for 198.51.100.14
OS details: Linux 4.15 - 5.6
OS details: Linux 5.4
"""

NMAP_NSE = """\
Nmap scan report for 192.0.2.20
Host is up.
| orphan-script: before any port
|_orphan-end
PORT    STATE SERVICE
21/tcp  open  ftp     vsftpd 3.0.3
| ftp-anon: Anonymous FTP login allowed (FTP code 230)
| -rw-r--r--    1 0        0               0 Dec 08 10:00 test.txt
|_Can't get directory listing: TIMEOUT
| ftp-syst:
|   STAT:
| FTP server status:
|_End of status
22/tcp  open  ssh
| : nameless value
| continues here
|_ends here
80/tcp  open  http
| http-methods:
|_  Supported Methods: GET HEAD POST OPTIONS
| http-title: Site doesn't have a title.
|_
443/tcp open  https
| ssl-cert: Subject: commonName=web.corp.local
| Not valid before: 2026-01-01T00:00:00
|_Not valid after:  2027-01-01T00:00:00
| ssl-date: 2026-12-08T10:00:00+00:00
8080/tcp open http-proxy
| lone-line-without-colon
|_http-open-proxy: Proxy might be open
Nmap scan report for 192.0.2.21
25/tcp open smtp Postfix smtpd
| smtp-commands: mail.corp.local, PIPELINING, SIZE 10240000
|_ 8BITMIME
| trailing-script: unflushed at end of output
"""

NMAP_NSE_SAME_SCRIPT_TWICE = """\
Nmap scan report for 192.0.2.22
80/tcp open http
| http-title: first
| http-title: second
|_http-server-header: nginx
8080/tcp open http
| http-title: other port
"""

NMAP_ANSI = (
    "\x1b[32mNmap scan report for \x1b[1mcolor.corp.local (192.0.2.30)\x1b[0m\n"
    "\x1b[0;33m22/tcp open ssh OpenSSH 8.9\x1b[0m\n"
    "\x1b]0;title\x07443/tcp open https\n"
)

NMAP_CRLF = (
    "Nmap scan report for 192.0.2.31\r\n"
    "PORT   STATE SERVICE\r\n"
    "22/tcp open  ssh\r\n"
    "80/tcp open  http\r\n"
    "Service Info: OS: Linux\r\n"
)

NMAP_ODD_BREAKS = (
    "Nmap scan report for 192.0.2.32\x0c22/tcp open ssh\x1c80/tcp open http\x85"
    "443/tcp open https\u20288080/tcp open http-alt\u2029"
    "OS details: Linux 5.15\x0b"
)

NMAP_WHITESPACE = (
    "  Nmap scan report for 192.0.2.33  \n"
    "\t22/tcp   open   ssh   OpenSSH 8.9  \n"
    "\x1f80/tcp open http\x1f\n"
    "\u3000443/tcp\u3000open\u3000https\u3000nginx\u3000\n"
    "prefix 8080/tcp open nope\n"
    "22/sctp open ssh\n"
    "-1/tcp open x\n"
)

NMAP_DUPLICATES = """\
Nmap scan report for 192.0.2.34
22/tcp open ssh OpenSSH 7.4
22/tcp open ssh OpenSSH 8.9
80/tcp open tcpwrapped
80/tcp open http nginx
"""

NMAP_VERSION_TEXT = """\
Nmap scan report for 192.0.2.35
80/tcp open http Apache httpd 2.4.41 ((Ubuntu))
8443/tcp open ssl/http-alt
2222/tcp   open     ssh      OpenSSH   8.9   (protocol 2.0)
5432/tcp open postgresql PostgreSQL DB 9.6.0 or later
"""

NMAP_MIXED_CASE_HOST = """\
Nmap scan report for HOST_a.Corp.Local (192.0.2.36)
22/tcp open ssh
Nmap scan report for 192.0.2.36
80/tcp open http
Nmap scan report for new-name.corp.local (192.0.2.36)
443/tcp open https
"""

NMAP_LINES_BEFORE_HOST = """\
22/tcp open ssh
OS details: Linux 5.15
Nmap scan report for 192.0.2.37
80/tcp open http
"""

NMAP_REPORT_BARE_WORD = "Nmap scan report for\n22/tcp open ssh\n"
NMAP_PAREN_NO_NAME = "Nmap scan report for (192.0.2.38)\n22/tcp open ssh\n"
NMAP_HOST_TRAILING = "Nmap scan report for 192.0.2.39 [host down]\n22/tcp open ssh\n"
NMAP_HEX_TOKEN = "Nmap scan report for abcdef\n22/tcp open ssh\n"
NMAP_IP_PAREN_IPV4_LIKE = "Nmap scan report for 192.0.2.40)\n22/tcp open ssh\n"

SHORT_NMAP = "Nmap scan report for 192.0.2.50\n22/tcp open ssh\n"  # < 50 chars total? no: see below
NMAP_LONG_NO_PORT_WORD = (
    "Starting Nmap 7.94\nNmap scan report for 192.0.2.51\nHost is up (0.001s latency).\n"
    "22/tcp   open  ssh\n"
)
NMAP_LONG_PORT_WORD = (
    "Starting Nmap 7.94\nNmap scan report for 192.0.2.52\nHost is up (0.001s latency).\n"
    "PORT STATE SERVICE\n"
)
NMAP_NO_PORT_TABLE = (
    "Nmap scan report for 192.0.2.53\nHost is up (0.001s latency).\nAll 1000 scanned ports are closed\n"
)

parse_cases = []


def add_parse(command, output, default_ip=None):
    parse_cases.append(
        ({"command": command, "output": output, "default_ip": default_ip},
         parse_dict(command, output, default_ip))
    )


# nmap
add_parse("nmap -sV -sC -O 10.0.0.5-7", NMAP_FULL)
add_parse("nmap -sV -sC -O 10.0.0.5-7", NMAP_FULL, "10.0.0.5")
add_parse("nmap -6 2001:db8::1", NMAP_IPV6)
add_parse("nmap -sV 192.0.2.4", NMAP_STATES)
add_parse("nmap -sU 192.0.2.4", NMAP_UDP)
add_parse("nmap dc01.corp.local", NMAP_HOSTNAME_ONLY)
add_parse("nmap dc01.corp.local", NMAP_HOSTNAME_ONLY, "10.0.0.5")
add_parse("nmap dc01.corp.local web01.corp.local", NMAP_HOSTNAME_ONLY_TWO, "10.0.0.5")
add_parse("nmap dead.corp.local", NMAP_DEAD_HEX, "10.0.0.5")
add_parse("nmap abcdef", NMAP_HEX_TOKEN, "10.0.0.5")
add_parse("nmap -sV 198.51.100.10", NMAP_OS)
add_parse("nmap -sV 198.51.100.11", NMAP_OS_SERVICE_INFO_FIRST)
add_parse("nmap -sV 198.51.100.12", NMAP_OS_LOWER)
add_parse("nmap -sV 198.51.100.13", NMAP_OS_TRAILING_SPACE)
add_parse("nmap -O 198.51.100.14", NMAP_OS_TWO_DETAILS)
add_parse("nmap --script default 192.0.2.20-21", NMAP_NSE)
add_parse("nmap --script http-title 192.0.2.22", NMAP_NSE_SAME_SCRIPT_TWICE)
add_parse("nmap 192.0.2.30", NMAP_ANSI)
add_parse("nmap 192.0.2.31", NMAP_CRLF)
add_parse("nmap 192.0.2.32", NMAP_ODD_BREAKS)
add_parse("nmap 192.0.2.33", NMAP_WHITESPACE)
add_parse("nmap 192.0.2.34", NMAP_DUPLICATES)
add_parse("nmap -sV 192.0.2.35", NMAP_VERSION_TEXT)
add_parse("nmap 192.0.2.36", NMAP_MIXED_CASE_HOST)
add_parse("nmap 192.0.2.37", NMAP_LINES_BEFORE_HOST)
add_parse("nmap 192.0.2.37", NMAP_LINES_BEFORE_HOST, "10.0.0.9")
add_parse("nmap", NMAP_REPORT_BARE_WORD, "10.0.0.9")
add_parse("nmap 192.0.2.38", NMAP_PAREN_NO_NAME, "10.0.0.9")
add_parse("nmap 192.0.2.39", NMAP_HOST_TRAILING)
add_parse("nmap 192.0.2.40", NMAP_IP_PAREN_IPV4_LIKE)
add_parse("nmap 192.0.2.41", "", "192.0.2.41")
add_parse("nmap 192.0.2.41", "")
add_parse("nmap 192.0.2.41", "", "")
add_parse("nmap 192.0.2.41", "no report here\n22/tcp open ssh\n", "192.0.2.41")

# executable detection and nmap sniffing fallback
add_parse("./scan.sh 192.0.2.50", NMAP_LONG_NO_PORT_WORD)
add_parse("./scan.sh 192.0.2.52", NMAP_LONG_PORT_WORD)
add_parse("./scan.sh 192.0.2.50", SHORT_NMAP)
add_parse("./scan.sh 192.0.2.53", NMAP_NO_PORT_TABLE)
add_parse("", NMAP_LONG_NO_PORT_WORD)
add_parse("echo nmap", NMAP_LONG_NO_PORT_WORD)
add_parse("echo nmap", "")
add_parse("cat nmap_hosts.txt", "SMB 10.0.0.5 445 DC01 [*] Windows Server 2019 (name:DC01) (domain:corp.local)\n")
add_parse("smbmap -H 10.0.0.5", "[+] IP: 10.0.0.5:445\tName: dc01.corp.local\n")
for cmd in (
    "sudo nmap -sV 192.0.2.4",
    "sudo -n nmap -sV 192.0.2.4",
    "proxychains4 -q nmap 192.0.2.4",
    "FOO=1 /usr/bin/nmap 192.0.2.4",
    "cd /tmp && nmap 192.0.2.4 | tee o.txt",
    "bash -c 'nmap 192.0.2.4'",
    "timeout 30 nmap 192.0.2.4",
    "nohup nmap 192.0.2.4 > out.txt 2>&1",
    "sudo -u root nmap 192.0.2.4",
    "NMAP 192.0.2.4",
    "/opt/Nmap/bin/NMAP 192.0.2.4",
    "echo hi; nmap 192.0.2.4",
    "nmap 'unbalanced 192.0.2.4",
):
    add_parse(cmd, NMAP_STATES)

# rustscan
RUSTSCAN_GREP = "192.0.2.60 -> [22,80,443]\n198.51.100.61 -> [8080]\n10.0.0.62 -> [21, 22]\n"
RUSTSCAN_GREP_ODD = "192.0.2.63 ->[22,,80,]\n192.0.2.64->[3389]\n192.0.2.65 -> []\n"
RUSTSCAN_OPEN = "Open 192.0.2.66:22\nOpen 192.0.2.66:80\nOpen 192.0.2.67:443\n  Open 192.0.2.68:8080\nopen 192.0.2.69:81\n"
RUSTSCAN_NMAP = (
    "Open 192.168.1.1:22\n"
    "Open 192.168.1.1:80\n"
    "Nmap scan report for 192.168.1.1\n"
    "Host is up.\n"
    "PORT   STATE SERVICE\n"
    "22/tcp open  ssh\n"
    "80/tcp open  http\n"
)
RUSTSCAN_NMAP_VERSIONS = (
    "\x1b[1;32mOpen 10.0.0.70:22\x1b[0m\n"
    "10.0.0.70 -> [22,80]\n"
    "Starting Nmap 7.94 ( https://nmap.org ) at 2026-12-08 10:00 UTC\n"
    "Nmap scan report for web.corp.local (10.0.0.70)\n"
    "Host is up (0.0010s latency).\n\n"
    "PORT   STATE SERVICE VERSION\n"
    "22/tcp open  ssh     OpenSSH 8.9p1\n"
    "80/tcp open  http    nginx 1.18.0\n"
    "|_http-title: Welcome\n"
)
add_parse("rustscan -a 192.0.2.60,198.51.100.61 --greppable", RUSTSCAN_GREP)
add_parse("rustscan -a 192.0.2.63", RUSTSCAN_GREP_ODD)
add_parse("rustscan -a 192.0.2.66", RUSTSCAN_OPEN)
add_parse("rustscan -a 192.168.1.1 -- -sV", RUSTSCAN_NMAP)
add_parse("rustscan -a 192.168.1.1 -- -sV", RUSTSCAN_NMAP, "192.168.1.1")
add_parse("rustscan -a 10.0.0.70 -- -sV -sC", RUSTSCAN_NMAP_VERSIONS)
add_parse("rustscan -a 10.0.0.70", RUSTSCAN_NMAP_VERSIONS, "10.0.0.70")
add_parse("rustscan -a 10.0.0.70", "")
add_parse("sudo rustscan -a 10.0.0.70", "Open 10.0.0.70:22\r\nOpen 10.0.0.70:23\r\n")

# masscan
MASSCAN_LIST = (
    "Discovered open port 80/tcp on 192.0.2.80\n"
    "Discovered open port 53/udp on 192.0.2.80\n"
    "Discovered open port 443/tcp on 198.51.100.81\n"
    "Discovered open port 22/tcp on 10.0.0.82\n"
)
MASSCAN_GREP = (
    "# Masscan 1.3.2 scan initiated Tue Dec  8 10:00:00 2026\n"
    "# Ports scanned: TCP(1;1-1) UDP(0;) SCTP(0;) PROTOCOLS(0;)\n"
    "Host: 192.0.2.83 ()\tPorts: 80/open/tcp//http//\n"
    "Host: 192.0.2.83 ()\tPorts: 443/open/tcp//https//\n"
    "Host: 192.0.2.84 ()   Ports: 53/open/udp//domain//\n"
    "Host: 192.0.2.85 (host.corp.local)\tPorts: 22/open/tcp//ssh//, 80/open/tcp//http//\n"
    "Host: 192.0.2.86 ()\tPorts: 22/closed/tcp//ssh//\n"
    "Host:198.51.100.87 ()Ports:8080/open/tcp//\n"
    "# Masscan done at Tue Dec  8 10:00:05 2026\n"
)
MASSCAN_ANSI = "\x1b[0mDiscovered open port 80/tcp on 192.0.2.88\x1b[0m\n"
MASSCAN_BAD = "Discovered open port 80/sctp on 192.0.2.89\nDiscovered open port x/tcp on 192.0.2.90\n"
add_parse("masscan -p1-65535 192.0.2.80 --rate 1000", MASSCAN_LIST)
add_parse("masscan -p80 192.0.2.83 -oG out.gnmap", MASSCAN_GREP)
add_parse("sudo masscan -p80 192.0.2.88", MASSCAN_ANSI)
add_parse("masscan -p80 192.0.2.89", MASSCAN_BAD)
add_parse("masscan -p80 192.0.2.80", MASSCAN_LIST, "10.0.0.1")
add_parse("masscan -p80 192.0.2.80", "")

# netexec
NXC_SMB = (
    "SMB         10.0.0.5   445    DC01             [*] Windows Server 2019 Build 17763 x64 (name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "SMB         10.0.0.5   445    DC01             [+] corp.local\\admin:Passw0rd!\n"
    "SMB         10.0.0.5   445    DC01             [*] Enumerated shares\n"
    "SMB         10.0.0.5   445    DC01             Share           Permissions     Remark\n"
)
NXC_MULTI = (
    "SMB         10.0.0.5   445    DC01             [*] Windows Server 2019 Build 17763 x64 (name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "SMB         10.0.0.6   445    FS01             [*] Windows Server 2016 Standard 14393 x64 (name:FS01) (domain:corp.local) (signing:False) (SMBv1:True)\n"
    "SMB         10.0.0.7   445    SRV1             [*] Windows Server 2022 (name:SRV1)\n"
    "SMB         10.0.0.8   445    LNX01            [*] Unix - Samba (name:LNX01) (domain:corp.local) (signing:FALSE)\n"
    "SMB         10.0.0.9   445    NOSIG            [*] Windows 10 (name:NOSIG) (domain:corp.local) (SIGNING:True)\n"
)
NXC_PROTOCOLS = (
    "WINRM       10.0.0.5   5985   DC01             [*] Windows Server 2019 Build 17763 (name:DC01) (domain:corp.local)\n"
    "LDAP        10.0.0.5   389    DC01             [*] Windows Server 2019 Build 17763 (name:DC01) (domain:corp.local) (signing:None) (channel binding:No TLS cert)\n"
    "SSH         10.0.0.9   22     10.0.0.9         [*] SSH-2.0-OpenSSH_8.9p1 Ubuntu-3\n"
    "RDP         10.0.0.6   3389   FS01             [*] Windows 10 or Windows Server 2016 Build 14393 (name:FS01) (domain:corp.local) (nla:True)\n"
    "MSSQL       10.0.0.10  1433   SQL01            [*] Windows Server 2019 Build 17763 (name:SQL01) (domain:corp.local)\n"
    "FTP         10.0.0.11  21     10.0.0.11        [*] Banner: vsFTPd 3.0.3\n"
    "SMB         10.0.0.5   445    DC01             [*] Windows Server 2019 Build 17763 x64 (name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "WINRM       10.0.0.5   5985   DC01             [+] corp.local\\admin:Passw0rd! (Pwn3d!)\n"
    "VNC         10.0.0.12  5900   10.0.0.12        [*] RFB 003.008\n"
    "WMI         10.0.0.5   135    DC01             [*] Windows Server 2019 Build 17763 (name:DC01) (domain:corp.local)\n"
)
NXC_COLOR = (
    "\x1b[1m\x1b[34mSMB\x1b[0m         10.0.0.5   445    DC01             \x1b[1m\x1b[34m[*]\x1b[0m Windows Server 2019 Build 17763 x64 "
    "(name:DC01) (domain:corp.local) (signing:True) (SMBv1:False)\n"
    "\x1b[1m\x1b[32mSMB\x1b[0m         10.0.0.5   445    DC01             \x1b[1m\x1b[32m[+]\x1b[0m corp.local\\admin:x\n"
)
NXC_EDGE = (
    "SMB 10.0.0.20 445 H1 [*] (name:H1) (domain:corp.local)\n"
    "SMB 10.0.0.21 445 H2 [*] Windows (name:H2)\r\n"
    "SMB 10.0.0.22 445 H3 [*]Windows (name:H3)\n"
    "SMB 10.0.0.23 445 H4 [-] Windows (name:H4)\n"
    "SMB 10.0.0.24 445 [*] Windows (name:H5)\n"
    "SMB 10.0.0.25 abc H6 [*] Windows (name:H6)\n"
    "SMB 10.0.0.26 445 H7 [*] Windows (name:)\n"
    "  SMB    10.0.0.27   445   H8   [*]   Windows Server (name:H8) (domain:)  \n"
    "SMB 10.0.0.28 445 H9 [*] Windows (name:H9) (domain:a) (domain:b)\n"
    "SMB\t10.0.0.29\t445\tH10\t[*]\tWindows (name:H10)\n"
    "X-Y 10.0.0.30 445 H11 [*] Windows (name:H11)\n"
    "SMB 10.0.0.31 99999 H12 [*] Windows (name:H12)\n"
    "SMB 10.0.0.5 445 DC01 [*] Windows (name:FIRST) (signing:True)\n"
    "SMB 10.0.0.5 445 DC01 [*] Linux (name:SECOND)\n"
    "SMB 10.0.0.5 445 DC01 [*] Enumerated shares (signing:False)\n"
)
NXC_LINUX = "SMB  10.10.10.3  445  METASPLOITABLE  [*] Unix (name:METASPLOITABLE) (domain:metasploitable)"
NXC_SSH = "SSH         10.0.0.9   22     10.0.0.9         [*] SSH-2.0-OpenSSH_8.9p1 Ubuntu-3\n"
add_parse("nxc smb 10.0.0.5 -u admin -p x --shares", NXC_SMB)
add_parse("nxc smb 10.0.0.5-9", NXC_MULTI)
add_parse("nxc smb nmap_hosts.txt", NXC_SMB)
add_parse("netexec winrm 10.0.0.5", NXC_PROTOCOLS)
add_parse("crackmapexec smb 10.0.0.5", NXC_SMB)
add_parse("cme smb 192.0.2.4", "SMB  192.0.2.4  445  HOST  [*] Windows 10 (name:HOST) (domain:corp)")
add_parse("nxc smb 10.0.0.5", NXC_COLOR)
add_parse("nxc smb 10.0.0.20-31", NXC_EDGE)
add_parse("nxc smb 10.10.10.3", NXC_LINUX)
add_parse("nxc ssh 10.0.0.9", NXC_SSH)
add_parse("proxychains nxc smb 10.0.0.5", NXC_SMB)
add_parse("nxc smb 10.0.0.5 | tee out.txt", NXC_SMB)
add_parse("nmap && nxc smb 10.0.0.5", NXC_SMB)  # nmap in command wins
add_parse("nxc smb 10.0.0.5", "")
write("parse", parse_cases)

# ---------------------------------------------------------------- executables
EXE_COMMANDS = [
    "", "nmap", "nmap -sV 192.0.2.4", "sudo nmap -sV 192.0.2.4", "sudo -u root nmap 192.0.2.4",
    "proxychains4 -q nmap 192.0.2.4", "proxychains-ng nmap x", "FOO=1 /usr/bin/nmap 192.0.2.4",
    "A=1 B=2 nmap x", "=bad nmap", "9X=1 nmap", "cd /tmp && nmap 192.0.2.4 | tee o.txt",
    "bash -c 'nmap 192.0.2.4'", "sh -c \"masscan -p80 192.0.2.4; nxc smb x\"", "bash -lc 'nmap x'",
    "bash -c", "bash -c ''", "bash script.sh", "/bin/zsh -c 'sudo rustscan -a x'", "dash -x -c nmap",
    "timeout 30 nmap x", "timeout 30s nmap x", "timeout 2m nmap x", "timeout 5x nmap x", "nice -n 10 nmap x",
    "stdbuf -oL nmap x", "env nmap x", "env FOO=1 nmap x", "command nmap x", "exec nmap x", "nohup nmap x &",
    "time nmap x", "nxc smb nmap_hosts.txt", "cat nmap.txt | nxc smb x", "echo nmap", "echo 'nmap' ; ls",
    "nmap 192.0.2.4 > out.txt 2>&1", "nmap 192.0.2.4 2>&1 | tee x", "nmap x || masscan y", "nmap x; masscan y",
    "(nmap x)", "{ nmap x; }", "nmap x & masscan y", "nmap x &", "nmap x &&", "&& nmap x", ";;", "| |",
    "NMAP x", "/opt/Tools/NMAP x", "./nmap", "../bin/Nmap x", "C:\\tools\\nmap.exe x", "nmap.exe x",
    "nmap 'unbalanced", "nmap \"unbalanced", "echo hi\\", "nmap # comment masscan y", "nmap x #masscan",
    "'nmap' x", "\"/usr/bin/nmap\" x", "n\\map x", "nm'a'p x", "''", "'' nmap", "-x nmap", "--flag",
    "sudo", "sudo sudo nmap", "sudo env FOO=1 timeout 5 nmap x", "sudo -E env -i nmap x",
    "nxc smb 192.0.2.4", "NXC smb x", "crackmapexec smb x", "cme smb x", "netexec ldap x",
    "rustscan -a x -- -sV", "RustScan -a x", "echo a;nmap x", "echo a&&nmap x", "echo a||nmap x",
    "echo a|nmap x", "echo a\nnmap x", "echo a\tnmap x", "nmap\tx", "  nmap  x  ", "\x1fnmap x",
    "\u3000nmap\u3000x", "nmap\x1cx", "FOO=\"a b\" nmap x", "FOO='a b' masscan x", "x=1", "x=1 y=2",
    "ls -la /tmp/nmap", "python3 nmap.py", "cd nmap && ls", "test $(nmap x) = 1", "echo `nmap x`",
    "nmap <(echo)", "nmap x >(cat)", "nmap 192.0.2.4 >> log", "cat < in.txt", "nmap&&masscan", "a;b;c",
    "bash -c 'bash -c \"nmap x\"'", "bash -c 'a && b'", "sh -c 'nmap x' extra", "sh -c nmap",
    "sh -c 'nmap x' -c masscan", "bash --norc -c 'masscan x'",
]
write("executables", [(c, sorted(_command_executables(c))) for c in EXE_COMMANDS])


# ---------------------------------------------------------------- merge duplicates
def mk(port, protocol="tcp", state="open", name=None, product=None, version=None, extra_info=None, scripts=None):
    return {"port": port, "protocol": protocol, "state": state, "name": name, "product": product,
            "version": version, "extra_info": extra_info, "script_output": scripts or {}}


MERGE_CASES = [
    [],
    [mk(22, name="ssh")],
    [mk(22, name="ssh"), mk(80, name="http"), mk(22, name="ssh", version="OpenSSH 8.9")],
    [mk(80, name="tcpwrapped"), mk(80, name="http", version="nginx 1.18")],
    [mk(80, name="http"), mk(80, name="tcpwrapped")],
    [mk(80, name="unknown"), mk(80, name="unknown")],
    [mk(80, name="tcpwrapped"), mk(80, name="unknown")],
    [mk(80, name="unknown"), mk(80, name="TCPWRAPPED|SSL")],
    [mk(80, name=None), mk(80, name="http")],
    [mk(80, name="http"), mk(80, name=None)],
    [mk(80, name=""), mk(80, name="")],
    [mk(80, name="  "), mk(80, name="http-alt")],
    [mk(80, state="filtered", name="http"), mk(80, state="open", name="http")],
    [mk(80, state="open"), mk(80, state="closed"), mk(80, state="open")],
    [mk(80, state="filtered"), mk(80, state="closed")],
    [mk(80, state=""), mk(80, state="open")],
    [mk(80, product="nginx", version="1.18"), mk(80, product="", version="")],
    [mk(80, product="Apache", version="2.4"), mk(80, product="nginx", version="1.18")],
    [mk(80, product=None), mk(80, product=None, version="x")],
    [mk(80, extra_info="first"), mk(80, extra_info="second")],
    [mk(80, scripts={"a": "1", "b": "2"}), mk(80, scripts={"b": "3", "c": "4"})],
    [mk(80, scripts={"z": "1"}), mk(80, scripts={}), mk(80, scripts={"y": "2", "z": "3"})],
    [mk(80, protocol="tcp", name="http"), mk(80, protocol="udp", name="unknown"), mk(80, protocol="tcp", name="https")],
    [mk(443, name="https"), mk(80, name="http"), mk(443, name="ssl/http"), mk(80, name="http")],
    [mk(80), mk(80), mk(80)],
    [mk(80, name="tcpwrapped"), mk(80, name="tcpwrapped")],
]


def to_info(d):
    return ServiceInfo(**d)


write("merge_duplicates", [
    (c, [asdict(s) for s in _merge_duplicate_services([to_info(d) for d in c])]) for c in MERGE_CASES
])

NAMES = [None, "", "  ", "unknown", "UNKNOWN", " Unknown ", "tcpwrapped", "TcpWrapped", "tcpwrapped|ssl",
         "ssl|tcpwrapped", "tcpwrapped|http", "http|tcpwrapped", "tcpwrapped|https", "https|tcpwrapped",
         "http", "HTTP", " http ", "https", "ssl/http", "ssh", "microsoft-ds", "ms-wbt-server"]
write("should_update_name", [
    ([a, b], _should_update_service_name(a, b)) for a in NAMES for b in NAMES
])

# ---------------------------------------------------------------- generic IPv4 scan
# The Python block lives inline in TaskOrchestrator._process_asset_discovery, so it is copied
# here verbatim (minus the DB part) and returns the sorted candidate list.


def scan_ipv4_py(stdout):
    ipv4_pattern = re.compile(r'(?<![\d.])(?:\d{1,3}\.){3}\d{1,3}(?![\d.])')
    ignore = {'127.0.0.1', '0.0.0.0', '255.255.255.255'}
    found_ips = set()
    for cand in ipv4_pattern.findall(stdout):
        if cand in ignore:
            continue
        try:
            addr = ipaddress.ip_address(cand)
        except ValueError:
            continue
        if addr.is_loopback or addr.is_unspecified or addr.is_multicast or addr.is_reserved:
            continue
        found_ips.add(cand)
    return sorted(found_ips)


IPV4_INPUTS = [
    "", "no addresses here", "10.0.0.5", "host 10.0.0.5 and 192.0.2.4, 198.51.100.7.",
    "127.0.0.1 0.0.0.0 255.255.255.255", "127.1.2.3 loopback", "0.1.2.3 this-network", "0.0.0.1",
    "224.0.0.1 multicast 239.255.255.250", "240.0.0.1 reserved 250.1.1.1 255.255.255.254",
    "223.255.255.255 ok 11.0.0.0", "256.1.1.1 300.2.2.2 1.2.3.999", "1.2.3.4.5 version", "v1.2.3.4",
    "1.2.3.4-5", "(1.2.3.4)", "ip=192.0.2.9;next", "192.0.2.9:445", "192.0.2.9/24", "x192.0.2.9",
    "192.0.2.9x", "192.0.2.9.", "192.0.2.9. next", ".192.0.2.9", "a.192.0.2.9", "192.0.2.9\n192.0.2.10\n",
    "01.2.3.4 leading zero", "1.02.3.4", "001.002.003.004", "0.0.0.0.0", "1.2.3", "1.2.3.", "1..2.3.4",
    "1.2.3.4 1.2.3.4 1.2.3.4", "10.0.0.20 10.0.0.3 10.0.0.100 9.9.9.9", "8.8.8.8\t8.8.4.4", "\u0661.2.3.4",
    "1.2.3.\u0664", "SMB 10.0.0.5 445 DC01 [*] Windows (name:DC01)", "Linux 4.15.0.32 kernel",
    "10.0.0.5,10.0.0.6;10.0.0.7|10.0.0.8", "172.16.0.1 172.31.255.255 169.254.1.1", "100.64.0.1 192.88.99.1",
    "1.2.3.4\u00a05.6.7.8", "1.2.3.4\u20285.6.7.8", "1234.5.6.7", "12.34.56.789",
]
write("scan_ipv4", [(s, scan_ipv4_py(s)) for s in IPV4_INPUTS])
