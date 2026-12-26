"""Bounded compatibility transport for audited mail workflows, using lucidos mail.

This is not a general IMAP client. Unsupported protocol operations fail closed.
Install alongside each migrated script; no secrets or HTTP attribution are handled here.
"""
import base64
import datetime
from email.header import decode_header, make_header
import json
import re
import subprocess


def call(account, verb, **fields):
    args = ["lucidos", "mail", verb, "--account", account]
    for key, value in fields.items():
        if value is not None:
            args += ["--" + key.replace("_", "-"),
                     json.dumps(value) if isinstance(value, (dict, list, bool)) else str(value)]
    result = subprocess.run(args, capture_output=True, text=True, timeout=135)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "lucidos mail failed")
    data = json.loads(result.stdout)
    if not isinstance(data, dict) or "error" in data:
        raise RuntimeError("Mailbox broker returned an error or invalid result")
    return data


def hdr(value):
    try:
        return str(make_header(decode_header(value or "")))
    except (LookupError, ValueError):
        return value or ""


def text_of(msg, limit=None):
    plain = html = None
    for part in msg.walk():
        if part.get_content_disposition() == "attachment":
            continue
        if part.get_content_type() not in ("text/plain", "text/html"):
            continue
        raw = part.get_payload(decode=True) or b""
        try:
            text = raw.decode(part.get_content_charset() or "utf-8", "replace")
        except LookupError:
            text = raw.decode("utf-8", "replace")
        if part.get_content_type() == "text/plain" and plain is None:
            plain = text
        elif html is None:
            html = re.sub(r"<[^>]+>", " ", text)
    return re.sub(r"\s+", " ", plain or html or "").strip()[:limit]


def wire(name):
    def encode(match):
        return "&" + base64.b64encode(match[0].encode("utf-16-be")).decode().rstrip("=").replace("/", ",") + "-"
    return re.sub(r"[^\x20-\x7e]+", encode, name.replace("&", "&-"))


def unicode_folder(name):
    name = name.decode() if isinstance(name, bytes) else name
    if name.startswith('"') and name.endswith('"'):
        name = re.sub(r'\\(.)', r'\1', name[1:-1])
    def decode(match):
        text = match[1].replace(",", "/")
        return base64.b64decode(text + "=" * (-len(text) % 4)).decode("utf-16-be") if text else "&"
    return re.sub(r"&([^-]*)-", decode, name)


def quoted(value):
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


class Session:
    """Legacy method shapes, restricted to the reviewed workflow operations.

    Every select pins UIDVALIDITY. UID calls require a preceding search in that
    epoch. Cached bare UIDs are deliberately refused; they cannot prove identity.
    """
    def __init__(self, account):
        self.account = account
        self.folder = None
        self.validity = None
        self.issued = set()
        self.capabilities = (b"MOVE",)

    def select(self, folder="INBOX", readonly=False):
        selected = unicode_folder(folder)
        data = call(self.account, "folder", folder=selected)
        if selected != self.folder or data["uid_validity"] != self.validity:
            self.issued.clear()
        self.folder = selected
        self.validity = data["uid_validity"]
        return "OK", [str(data["exists"]).encode()]

    def capability(self):
        return "OK", [b"MOVE"]

    def noop(self):
        return "OK", []

    def logout(self):
        return "BYE", []

    def list(self):
        rows = call(self.account, "folders")["folders"]
        return "OK", [("(" + " ".join("\\" + flag for flag in row["attributes"]) + ") " +
                       (quoted(row["delimiter"]) if row["delimiter"] else "NIL") + " " +
                       quoted(wire(row["name"]))).encode() for row in rows]

    def status(self, folder, fields):
        data = call(self.account, "folder", folder=unicode_folder(folder))
        return "OK", [f'(MESSAGES {data["exists"]})'.encode()]

    def uid(self, command, *args):
        command = command.upper()
        if command == "SEARCH":
            search = " ".join(x.decode() if isinstance(x, bytes) else str(x) for x in args[1:])
            exact = None
            match = re.fullmatch(r'HEADER Message-ID (.+)', search, re.I)
            if match:
                value = match[1]
                exact = (re.sub(r'\\(.)', r'\1', value[1:-1]) if value.startswith('"') and value.endswith('"') else value).strip().strip("<>")
            before, epoch, uids, pages = None, self.validity, [], 0
            while True:
                page = call(self.account, "find", folder=self.folder, search=search,
                            limit=100, before_uid=before, uid_validity=epoch)
                if page["uid_validity"] != epoch:
                    raise RuntimeError("UIDVALIDITY changed; refresh before retry")
                uids += [int(m["uid"]) for m in page["messages"]
                         if exact is None or m["message_id"].strip("<>") == exact]
                cursor = page["next_before_uid"]
                pages += 1
                if cursor is not None and (cursor <= 0 or (before is not None and cursor >= before)):
                    raise RuntimeError("Mailbox pagination did not advance")
                before = cursor
                if before is None:
                    break
                if pages >= 100:
                    raise RuntimeError("Migration search exceeds 10000 messages; narrow the date window")
            if exact is not None and len(uids) > 1:
                raise RuntimeError("Ambiguous Message-ID; use an epoch-qualified identity")
            self.issued.update(uids)
            return "OK", [" ".join(map(str, sorted(uids))).encode()]
        uid = int(args[0])
        if uid not in self.issued:
            raise RuntimeError("Unverified cached UID; refresh the message listing before retry")
        ref = {"kind": "uid", "uid": uid, "uid_validity": self.validity}
        if command == "FETCH":
            data = call(self.account, "read", folder=self.folder, message=ref)
            if data["uid_validity"] != self.validity:
                raise RuntimeError("UIDVALIDITY changed; refresh before retry")
            message = data["message"]
            raw = base64.b64decode(message["raw_base64"], validate=True)
            date = message.get("internal_date")
            internal = (datetime.datetime.fromisoformat(date).strftime("%d-%b-%Y %H:%M:%S %z") if date else None)
            flags = " ".join("\\" + flag for flag in message["flags"])
            meta = f"1 (UID {uid} FLAGS ({flags})" + (f' INTERNALDATE "{internal}"' if internal else "")
            return "OK", [(meta.encode(), raw), b")"]
        if command == "STORE" and args[1] in ("+FLAGS.SILENT", "-FLAGS.SILENT") and args[2] == r"(\Seen)":
            verb = "seen" if args[1].startswith("+") else "unread"
            call(self.account, verb, folder=self.folder, message=ref)
            return "OK", []
        raise RuntimeError(f"Unsupported legacy operation {command}; use lucidos mail")

    def move(self, uid, destination):
        uid = int(uid)
        if uid not in self.issued:
            raise RuntimeError("Unverified cached UID; refresh before retry")
        call(self.account, "archive", folder=self.folder,
             message={"kind": "uid", "uid": uid, "uid_validity": self.validity},
             destination=unicode_folder(destination))
        self.issued.remove(uid)


def move(session, caps, uids, destination):
    values = uids if isinstance(uids, list) else [uids]
    for uid in values:
        session.move(uid, destination)
    return True, None


def unsupported_send(*args, **kwargs):
    raise RuntimeError("Send unsupported by this migration: References, Answered and provider Sent filing require an engine-confirmed implementation. No mail sent. Use the existing confirmed draft flow for supported drafts.")
