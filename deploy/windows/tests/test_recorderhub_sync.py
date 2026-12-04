"""RecorderHub 自动归档离线回归。

不接触真实 RecorderHub 数据库、不提交真实GPU作业；验证确定性分组、
记录重复导入与时间轴构造规则。生产全链路另以只读核验状态反馈。
"""

from __future__ import annotations

import importlib.util
from pathlib import Path
import sqlite3
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def load_script(filename: str, alias: str):
    spec = importlib.util.spec_from_file_location(alias, ROOT / filename)
    module = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(module)
    return module


archive = load_script("recorderhub-backfill.py", "archive_backfill")
audio = load_script("recorderhub-audio-backfill.py", "archive_audio")


class RecorderHubBackfillTests(unittest.TestCase):
    def test_ready_only_when_entire_lecture_succeeded(self):
        with tempfile.TemporaryDirectory() as temporary:
            db = sqlite3.connect(Path(temporary) / "unit.db")
            db.row_factory = sqlite3.Row
            db.execute(
                """CREATE TABLE tasks (
                  course_key TEXT, semester TEXT, course_name TEXT, teacher_name TEXT,
                  date TEXT, start_time TEXT, end_time TEXT, id TEXT,
                  transcript_text TEXT, status TEXT, mp4_url TEXT)"""
            )
            rows = [
                ("courseA", "semester", "神经系统", "教师", "2026-12-04", "08:00",
                 "08:45", "t1", "第一段", "succeeded", ""),
                ("courseA", "semester", "神经系统", "教师", "2026-12-04", "08:55",
                 "09:40", "t2", "第二段", "succeeded", ""),
                ("courseB", "semester", "实验课", "教师", "2026-12-04", "10:00",
                 "10:45", "t3", "", "failed", ""),
                ("courseTest", "semester", "SmokeTest", "测试", "2026-12-04", "12:00",
                 "12:30", "t4", "这是假课", "succeeded", ""),
            ]
            db.executemany("INSERT INTO tasks VALUES (?,?,?,?,?,?,?,?,?,?,?)", rows)
            ready = archive.get_ready_lectures(db)
            self.assertEqual(len(ready), 1)
            self.assertEqual(ready[0][0], "courseA")
            text = archive.render_transcript(*ready[0])
            self.assertIn("第一段", text)
            self.assertIn("第二段", text)
            self.assertLess(text.find("第一段"), text.find("第二段"))
            self.assertIn("无逐字时间轴", text)
            db.close()

    def test_srt_is_based_on_real_monotonic_gateway_timestamps(self):
        sample = {"tokens": ["你", "好", "！"], "timestamps": [1.2, 1.5, 1.9], "duration": 2.3}
        result = audio.result_to_srt(sample)
        self.assertIn("00:00:01,200 --> 00:00:02,300", result)
        self.assertIn("你好！", result)
        for bad in (
            {"tokens": ["a"], "timestamps": []},
            {"tokens": ["a", "b"], "timestamps": [3.0, 2.0]},
            {"tokens": ["a"], "timestamps": [float("nan")]},
        ):
            with self.assertRaises(ValueError):
                audio.result_to_srt(bad)

    def test_timestamp_format_never_extrapolates_class_time(self):
        self.assertEqual(audio.cue_time(3601.275), "01:00:01,275")
        self.assertEqual(audio.cue_time(0), "00:00:00,000")

    def test_no_credentials_sent_to_smartclass_downloads(self):
        class Response:
            status_code = 404
            is_redirect = False

            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

        old_get = audio.requests.Session.get
        seen = []

        def fake_get(self, url, **kwargs):
            seen.append((self.headers.get("Authorization"), url, kwargs))
            return Response()

        audio.requests.Session.get = fake_get
        try:
            with tempfile.TemporaryDirectory() as tmp:
                client = audio.requests.Session()
                client.headers["Authorization"] = "Bearer secret-must-stay-local"
                self.assertFalse(audio.download_video(
                    client, "https://tmuvod.smartclass.cn:8010/404.mp4", Path(tmp) / "out.mp4"
                ))
                self.assertIsNone(seen[0][0])
                self.assertFalse(seen[0][2]["allow_redirects"])
        finally:
            audio.requests.Session.get = old_get


if __name__ == "__main__":
    unittest.main()
