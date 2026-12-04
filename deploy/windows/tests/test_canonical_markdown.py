"""Canonical ASR、Notes、Summary三文件存储的无损回归。

只在系统TempDirectory创建SQLite和Markdown；绝不修改ClassFlow生产库。
覆盖同一课堂唯一ASR、幂等、内容冲突拒绝、路径穿越、原稿缺失及未产生笔记。
"""

from __future__ import annotations

import importlib.util
from pathlib import Path
import sqlite3
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "canonical-markdown.py"
spec = importlib.util.spec_from_file_location("canonical_script", SCRIPT)
canonical = importlib.util.module_from_spec(spec)
assert spec and spec.loader
spec.loader.exec_module(canonical)


class CanonicalTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="canonical-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "data").mkdir()
        self.artifacts = self.root / "data/artifacts"
        self.artifacts.mkdir()
        self.db = sqlite3.connect(self.root / "data/classflow.db")
        self.db.execute(
            """CREATE TABLE tasks (
                 course_key TEXT,merged_markdown_path TEXT,status TEXT,
                 date TEXT,id TEXT,transcript_text TEXT
               )"""
        )
        self.db.execute(
            """CREATE TABLE lecture_notes(
                 course_key TEXT,status TEXT,notes_markdown TEXT,
                 summary_markdown TEXT
               )"""
        )
        self.course = "2026-2027-1/神经系统/2026-12-04-杨凤蕊/merged"
        (self.artifacts / self.course).mkdir(parents=True)
        self.asr = self.artifacts / self.course / "course.md"
        self.asr.write_bytes(b"# ASR original transcript\nAll three segments")
        self.db.executemany(
            "INSERT INTO tasks VALUES (?,?,?,?,?,?)",
            [
                ("one-course", self.course + "/course.md", "succeeded", "2026-12-04", "seg-1", None),
                ("one-course", self.course + "/course.md", "succeeded", "2026-12-04", "seg-2", None),
                ("one-course", self.course + "/course.md", "succeeded", "2026-12-04", "seg-3", None),
            ],
        )
        self.notes = "# 中文笔记\n内容"
        self.summary = "# 摘要\n考试重点"
        self.db.execute(
            "INSERT INTO lecture_notes VALUES (?,?,?,?)",
            ("one-course", "succeeded", self.notes, self.summary),
        )
        self.db.commit()

    def tearDown(self):
        self.db.close()

    def test_one_lecture_three_canonical_files_and_repeat_is_idempotent(self):
        expected = {"asr_verified": 1, "notes_exported": 1,
                    "summary_exported": 1, "missing_notes": 0}
        self.assertEqual(canonical.run(self.root, apply=True, limit=None), expected)
        self.assertEqual(canonical.run(self.root, apply=True, limit=None), expected)
        self.assertEqual((self.artifacts/self.course/"notes.md").read_bytes(), self.notes.encode())
        self.assertEqual((self.artifacts/self.course/"summary.md").read_bytes(), self.summary.encode())
        self.assertEqual(self.asr.read_bytes(), b"# ASR original transcript\nAll three segments")
        self.assertEqual(self.db.execute("SELECT count(*) FROM canonical_markdown_files").fetchone()[0], 3)

    def test_existing_different_notes_never_overwritten(self):
        (self.artifacts / self.course / "notes.md").write_bytes(b"UNRELATED USER CONTENT")
        with self.assertRaises(ValueError):
            canonical.run(self.root, apply=True, limit=None)
        self.assertEqual((self.artifacts / self.course / "notes.md").read_bytes(), b"UNRELATED USER CONTENT")

    def test_untrusted_artifact_path_cannot_escape_root(self):
        with self.assertRaises(ValueError):
            canonical.valid_path(self.artifacts, "../../secret.txt")
        with self.assertRaises(ValueError):
            canonical.valid_path(self.artifacts, "C:/Windows/system32/config")

    def test_incomplete_lecture_skipped_without_damaging_existing(self):
        self.db.execute(
            "INSERT INTO tasks VALUES ('one-course',?, 'failed','2026-12-04','missing',NULL)",
            (self.course + "/course.md",),
        )
        self.db.commit()
        counts = canonical.run(self.root, apply=True, limit=None)
        self.assertEqual(counts["asr_verified"], 0)
        self.assertFalse((self.artifacts / self.course / "notes.md").exists())


if __name__ == "__main__":
    unittest.main()
