#!/usr/bin/env python3
"""从ClassFlow SQLite逐步剥离重复的业务长正文。

用户要求“SQLite只存任务索引、状态、日志，业务内容每堂课仅三份Markdown”。
为了不破坏正在转录的课程或历史恢复能力，这个工具必须分阶段执行：

阶段1（本工具可安全自动执行）：
  - 成功、已邮件发送的Notes和摘要，先逐字校验Canonical notes.md/summary.md，
    然后将SQLite旧notes_markdown/summary_markdown置NULL；
  - 成功片段的transcript_json，先把内容与仍保存的segment.json逐个JSON
    语义比较完全相同，然后将SQLite巨大JSON字段置NULL。
  - 保留SQLite transcript_text供旧的片段/Notes恢复及RecordHub历史时间轴队列。

阶段2（尚须完整的时间轴归档与所有消费者切换后另做）：
  - 逐课堂移除segment.md/segment.json/manifest与SQLite transcript_text；
  - 禁止在RecordHub真实音频时间轴/文本与Canonical归档尚未校验前执行。

默认只审计。--apply才会写入。任何文件冲突/未发邮件/待执行任务直接拒绝。
生产进程需已切换到具备Canonical fallback的新Rust Daemon后才能--apply。
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sqlite3
import sys

ROOT = Path(r"D:\AppData\ClassFlow\production")


def confirm_canonical(db: sqlite3.Connection, root: Path, course_key: str,
                      kind: str, original: str) -> bool:
    item = db.execute(
        "SELECT artifact_path,sha256 FROM canonical_markdown_files "
        "WHERE course_key=? AND kind=?",
        (course_key, kind),
    ).fetchone()
    if item is None:
        return False
    relative, checksum = item
    path = (root / relative.replace("/", "\\")).resolve()
    if not path.is_relative_to(root.resolve()) or not path.is_file():
        raise ValueError(f"Canonical路径损坏或越界: {course_key} {kind}")
    bytes_ = path.read_bytes()
    if hashlib.sha256(bytes_).hexdigest() != checksum:
        raise ValueError(f"Canonical SHA256已不匹配: {course_key} {kind}")
    if bytes_ != original.encode("utf-8"):
        raise ValueError(f"Canonical文件内容与SQLite不同: {course_key} {kind}")
    return True


def verify_segment_json(root: Path, relative: str, transcript: str) -> bool:
    """逐段语义相同才可剥离SQLite中大约70MB的重复 JSON。"""
    path = (root / relative.replace("/", "\\")).resolve()
    if not path.is_relative_to(root.resolve()) or not path.is_file():
        raise ValueError(f"缺少历史分段JSON备份: {relative}")
    try:
        return json.loads(path.read_bytes()) == json.loads(transcript)
    except (ValueError, UnicodeDecodeError) as exc:
        raise ValueError(f"分段JSON无法解码，不能清理SQLite正文: {relative}") from exc


def run(root: Path, apply: bool, db_override: Path | None = None) -> dict[str, int]:
    db_path = db_override if db_override is not None else root / "data/classflow.db"
    artifact_root = root / "data/artifacts"
    db = sqlite3.connect(db_path, timeout=30)
    db.row_factory = sqlite3.Row
    result = {"notes_verified": 0, "summary_verified": 0,
              "json_verified": 0, "bytes_redundant": 0}
    try:
        active = db.execute(
            "SELECT count(*) FROM tasks WHERE status IN ('pending','running')"
        ).fetchone()[0]
        if active:
            raise RuntimeError(
                f"仍有{active}个在途ASR任务，不允许剥离任何SQLite正文"
            )
        jobs = db.execute(
            """SELECT lecture_key,course_key,notes_markdown,summary_markdown,
                      summary_email_sent_at,status
               FROM lecture_notes ORDER BY date,lecture_key"""
        ).fetchall()
        note_keys = []
        for job in jobs:
            if job["status"] != "succeeded" or not job["summary_email_sent_at"]:
                continue
            notes = job["notes_markdown"]
            summary = job["summary_markdown"]
            if notes is None and summary is None:
                continue
            if notes is None or summary is None:
                raise RuntimeError(
                    "Notes和摘要只剩一份SQLite正文，需先检查迁移状态"
                )
            if not confirm_canonical(db, artifact_root, job["course_key"], "notes", notes):
                continue
            if not confirm_canonical(db, artifact_root, job["course_key"], "summary", summary):
                continue
            result["notes_verified"] += 1
            result["summary_verified"] += 1
            result["bytes_redundant"] += len(notes.encode()) + len(summary.encode())
            note_keys.append(job["lecture_key"])

        json_ids = []
        for task in db.execute(
            """SELECT id,transcript_json,segment_json_path FROM tasks
               WHERE status='succeeded' AND transcript_json IS NOT NULL
               ORDER BY date,id"""
        ):
            if not task["segment_json_path"]:
                raise RuntimeError(f"成功任务的分段JSON路径不存在: {task['id']}")
            if not verify_segment_json(
                artifact_root, task["segment_json_path"], task["transcript_json"]
            ):
                raise RuntimeError(f"SQLite与原段JSON内容不一致: {task['id']}")
            result["json_verified"] += 1
            result["bytes_redundant"] += len(task["transcript_json"].encode())
            json_ids.append(task["id"])

        if apply:
            # 脚本无权删除/修改任何真实Markdown或RecorderHub录音。
            # 全部预检通过后才在单个SQLite事务内执行，出现错误整体回滚。
            with db:
                db.executemany(
                    "UPDATE lecture_notes SET notes_markdown=NULL,summary_markdown=NULL "
                    "WHERE lecture_key=? AND status='succeeded' "
                    "AND summary_email_sent_at IS NOT NULL",
                    [(key,) for key in note_keys],
                )
                db.executemany(
                    "UPDATE tasks SET transcript_json=NULL "
                    "WHERE id=? AND status='succeeded'",
                    [(key,) for key in json_ids],
                )
        return result
    finally:
        db.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument(
        "--db", type=Path,
        help="供隔离数据库演练使用；绝不直接复制或覆盖真实生产SQLite"
    )
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    print("COMPACTOR_RESULT", run(args.root, args.apply, args.db), "APPLY", args.apply)
    return 0


if __name__ == "__main__":
    sys.exit(main())
