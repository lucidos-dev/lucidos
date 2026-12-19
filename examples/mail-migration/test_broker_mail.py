"""Sanitized workflow fixtures. No network, stored credentials or real mailbox."""
import base64
import imaplib
import json
import subprocess
import unittest
from unittest.mock import patch

import broker_mail as B

RAW = b'Message-ID: <stable@example.com>\r\nReferences: <parent@example.com>\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<b>Body</b>\r\n'


class MigrationTests(unittest.TestCase):
    def setUp(self):
        self.calls = []
        self.epoch = 7
        self.duplicate = False
        self.fail = False
        self.patch = patch.object(B.subprocess, 'run', self.cli)
        self.patch.start()
        self.addCleanup(self.patch.stop)

    def cli(self, args, **kwargs):
        self.calls.append(args)
        self.assertEqual(args[:2], ['lucidos', 'mail'])
        self.assertEqual(kwargs['timeout'], 135)
        fields = dict(zip(args[3::2], args[4::2]))
        self.assertEqual(fields['--account'], 'demo')
        verb = args[2]
        if self.fail:
            return subprocess.CompletedProcess(args, 1, '', 'broker unavailable')
        if verb == 'folder':
            data = dict(exists=2, uid_validity=self.epoch, uid_next=44)
        elif verb == 'find':
            second = '--before-uid' in fields
            rows = [dict(uid=42 if second else 43, message_id='stable@example.com' if second or self.duplicate else 'other@example.com')]
            data = dict(messages=rows, uid_validity=self.epoch, next_before_uid=None if second else 43)
        elif verb == 'read':
            self.assertEqual(json.loads(fields['--message'])['uid_validity'], self.epoch)
            data = dict(uid_validity=self.epoch, message=dict(raw_base64=base64.b64encode(RAW).decode(), flags=['Seen', 'Answered'], internal_date='2026-11-12T10:11:12+00:00'))
        else:
            data = dict(ok=True)
        return subprocess.CompletedProcess(args, 0, json.dumps(data), '')

    def session(self):
        session = B.Session('demo')
        session.select('INBOX', readonly=True)
        return session

    def test_pagination_mime_flags_date_and_epoch(self):
        session = self.session()
        self.assertEqual(session.uid('SEARCH', None, 'UNDELETED')[1], [b'42 43'])
        session.select('INBOX', readonly=True)
        meta, raw = session.uid('FETCH', b'42', '(FLAGS BODY.PEEK[])')[1][0]
        self.assertEqual(raw, RAW)
        self.assertIn(b'\\Answered', imaplib.ParseFlags(meta))
        self.assertIsNotNone(imaplib.Internaldate2tuple(meta))
        session.move(42, B.quoted(B.wire('旅行/受信')))
        self.assertEqual(self.calls[-1][2], 'archive')
        self.assertEqual(self.calls[-1][-1], '旅行/受信')

    def test_unverified_and_changed_epoch_uids_refused(self):
        session = self.session()
        with self.assertRaisesRegex(RuntimeError, 'Unverified'):
            session.uid('FETCH', b'42', '(BODY.PEEK[])')
        session.uid('SEARCH', None, 'UNDELETED')
        self.epoch = 8
        session.select('INBOX')
        with self.assertRaisesRegex(RuntimeError, 'Unverified'):
            session.move(42, 'Archive')

    def test_exact_message_id_does_not_select_substring_or_duplicate(self):
        session = self.session()
        self.assertEqual(session.uid('SEARCH', None, 'HEADER', 'Message-ID', '"<stable@example.com>"')[1], [b'42'])
        self.duplicate = True
        with self.assertRaisesRegex(RuntimeError, 'Ambiguous'):
            session.uid('SEARCH', None, 'HEADER', 'Message-ID', '"<stable@example.com>"')

    def test_no_empty_success_on_failure_or_send(self):
        self.fail = True
        with self.assertRaisesRegex(RuntimeError, 'unavailable'):
            self.session()
        before = len(self.calls)
        with self.assertRaisesRegex(RuntimeError, 'References, Answered'):
            B.unsupported_send()
        self.assertEqual(len(self.calls), before)

    def test_header_decoding_matches_legacy_identity_display(self):
        self.assertEqual(B.hdr('=?utf-8?q?Example_=C3=A6?='), 'Example æ')
        self.assertEqual(B.hdr('=?unknown-charset?q?Example?='), '=?unknown-charset?q?Example?=')

    def test_wire_folder_roundtrip(self):
        for name in ['INBOX', 'A&B', '旅行/受信', '📬', 'Quotes"/Back\\slash']:
            self.assertEqual(B.unicode_folder(B.quoted(B.wire(name))), name)


if __name__ == '__main__':
    unittest.main()
