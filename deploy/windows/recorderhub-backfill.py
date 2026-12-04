#!/usr/bin/env python3
"""ClassFlow → RecorderHub：可靠地补录历史课堂原文（无需伪造时间轴）。

本工具只通过 RecorderHub **官方 CLI** 写入录音库，不直接改它的数据库。
ClassFlow 的 SQLite 只保存工作状态、SHA-256 和 RecorderHub 记录 ID。

为什么先导入纯文本：
    旧 ClassFlow 录播的 M4A 在转录完成后已经清理，不能为原文编造字词时间戳。
    先按课程日期/老师合并 45 分钟分段，生成一条 RecorderHub 文本记录；
    后续如果能取回 MP4，再由受限的独立后台队列补音频与强制对齐。

安全性：
    1. 不处理有 failed/pending/running 片段的课堂，防止历史残稿被当成完整稿；
    2. RecorderHub 自带内容 SHA-256 去重，CLI 成功、校验后才提交本地状态；
    3. 中断后重跑完全幂等；失败时不会删除已有 ASR 和媒体备份；
    4. --dry-run 是默认行为；真正写入必须显式 --apply。
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import os
import pathlib
import re
import sqlite3
import subprocess
import sys
import tempfile

DEFAULT_DB = pathlib.Path(r"D:\AppData\ClassFlow\production\data\classflow.db")
DEFAULT_RECORDERHUB = pathlib.Path(r"D:\Workspace\RecorderHub\target\release\recorderhub.exe")
DEFAULT_HUB_ROOT = pathlib.Path(r"D:\Recordings\RecorderHub")


def init_state(db: sqlite3.Connection) -> None:
    """幂等建立本地索引；完整转录继续以原 SQLite 任务表为准。"""
    db.execute(
        """CREATE TABLE IF NOT EXISTS recorderhub_archives (
          course_key TEXT PRIMARY KEY,
          recorderhub_id INTEGER,
          transcript_sha256 TEXT NOT NULL,
          status TEXT NOT NULL DEFAULT 'pending',
          audio_status TEXT NOT NULL DEFAULT 'awaiting_source',
          error TEXT,
          updated_at TEXT NOT NULL
        )"""
    )
    db.commit()


def get_ready_lectures(db: sqlite3.Connection) -> list[tuple[str, list[sqlite3.Row]]]:
    """整堂课全部片段完成后才能导入；按课堂而非45分钟段计数。"""
    rows = db.execute(
        """SELECT course_key, semester, course_name, teacher_name, date,
                  start_time, end_time, id, transcript_text, status, mp4_url
           FROM tasks
           ORDER BY date, course_key, start_time, end_time, id"""
    ).fetchall()
    grouped: dict[str, list[sqlite3.Row]] = {}
    for row in rows:
        grouped.setdefault(row["course_key"], []).append(row)
    ready = []
    for key, tasks in grouped.items():
        # 历史数据里可能混入早期验证流的 SmokeTest；测试录播不是大学课堂，
        # 不应被归档器自动当成正式课程的讲义与原声素材。
        if tasks[0]["course_name"].strip().lower() in {"smoketest", "test", "testcourse"}:
            continue
        if not tasks or any(task["status"] != "succeeded" for task in tasks):
            continue
        if not all((task["transcript_text"] or "").strip() for task in tasks):
            continue
        ready.append((key, tasks))
    return ready


def get_irrecoverable_partial_lectures(
    db: sqlite3.Connection,
) -> list[tuple[str, list[sqlite3.Row], int]]:
    """只补没有未来排队任务、且旧异常确定的残存ASR，绝不把它说成完整课堂。

    例如2026年4/5月已有一段成功原文，另一段旧ASR无有效片段；
    或2026年9月旧录像源404。一旦标记“部分原文”，不能虚构缺失片段。
    本方法不接收现在正在补跑的2026年11/12月课程。
    """
    rows = db.execute(
        """SELECT course_key, semester, course_name, teacher_name, date,
                  start_time, end_time, id, transcript_text, status, mp4_url
           FROM tasks WHERE date < '2026-10-01'
           ORDER BY date, course_key, start_time, end_time, id"""
    ).fetchall()
    grouped: dict[str, list[sqlite3.Row]] = {}
    for row in rows:
        grouped.setdefault(row["course_key"], []).append(row)
    result = []
    for key, tasks in grouped.items():
        success = [
            row for row in tasks
            if row["status"] == "succeeded" and (row["transcript_text"] or "").strip()
        ]
        failures = sum(row["status"] == "failed" for row in tasks)
        if success and failures and len(success) + failures == len(tasks):
            result.append((key, success, failures))
    return result


def render_transcript(key: str, rows: list[sqlite3.Row]) -> str:
    """稳定顺序与稳定内容是跨进程断点续传和去重的必要条件。

    标题中的开始/结束时间只代表课程分段边界，不代表逐字时间戳。
    只有 RecorderHub 的 Forced Aligner 完成后才能提供真正的 utterance 时间轴。
    """
    first = rows[0]
    text = [
        f"# {first['date']} {first['course_name']} · {first['teacher_name']}",
        f"ClassFlow 课堂键：{key}",
        "历史课堂 ASR 原文；本版本无逐字时间轴，分段时间仅为录播片段标签。",
        "",
    ]
    for index, row in enumerate(rows, start=1):
        text.extend(
            (
                f"## 录播片段 {index}（{row['start_time']}—{row['end_time']}）",
                row["transcript_text"].strip(),
                "",
            )
        )
    return "\n".join(text).rstrip() + "\n"


def call_cli(exe: pathlib.Path, root: pathlib.Path, *args: str) -> str:
    """无需 shell，直接给 Win32 命令行 Unicode 参数，避免课程中文名称损坏。"""
    result = subprocess.run(
        [str(exe), "--root", str(root), *args],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=180,
    )
    if result.returncode:
        raise RuntimeError(
            f"RecorderHub 命令退出 {result.returncode}: "
            + result.stderr.strip()[-400:]
        )
    return result.stdout.strip()


def import_text(
    exe: pathlib.Path,
    root: pathlib.Path,
    hub_db: pathlib.Path,
    key: str,
    rows: list[sqlite3.Row],
    contents: str,
    partial: bool = False,
) -> int:
    """CLI 内置完整文本内容去重；后续状态更新失败也能安全重试。"""
    first = rows[0]
    title = f"{first['date']} {first['course_name']} · {first['teacher_name']}"
    if partial:
        title += "（部分录播缺失）"
    start = first["start_time"].strip()
    if len(start) == 5:
        start += ":00"
    if not re.fullmatch(r"\d\d:\d\d:\d\d", start):
        raise ValueError(f"不可信课堂开始时间：{start!r}")
    stamp = f"{first['date']} {start}"
    with tempfile.TemporaryDirectory(prefix="classflow-recorderhub-") as temp:
        path = pathlib.Path(temp) / (hashlib.sha256(key.encode()).hexdigest() + ".txt")
        # 在 Windows，Path.write_text() 的默认文本换行会把 \n 改写成
        # \r\n，导致我们按UTF-8原文计算的 SHA-256 与 RecorderHub 实际读取
        # 的字节哈希不一致。强制按原始UTF-8字节写入，避免操作系统换行转换。
        path.write_bytes(contents.encode("utf-8"))
        result = call_cli(
            exe, root, "import-text", str(path),
            "--source", "classflow_smartclass_partial" if partial else "classflow_smartclass",
            "--title", title,
            "--start-at", stamp,
            "--tag", "classflow",
            "--tag", first["semester"],
            "--tag", first["course_name"],
            *(["--tag", "partial-transcript"] if partial else []),
        )
    match = re.search(r"recording_id=(\d+)", result)
    if not match:
        raise RuntimeError(f"RecorderHub 未返回 recording_id: {result[:160]}")
    recording_id = int(match.group(1))
    note = (
        "ClassFlow SmartClass 课程归档；"
        f"课堂键：{key}；原分段数量：{len(rows)}。 "
        "该记录目前是无逐字时间轴的原文；等待可用原始录播补回音频及 Forced Alignment。"
    )
    if partial:
        note += "特别说明：旧课程部分录播下载/转写失败，只有当前可用片段，不能当作整堂课的完整记录。"
    call_cli(
        exe, root, "recording", "update", str(recording_id),
        "--purpose", "大学医学课堂学习",
        "--note", note,
    )
    # 只读检查 RecorderHub 数据库实际提交；不通过直接 SQL 修改它。
    hub = sqlite3.connect(f"file:{hub_db}?mode=ro", uri=True, timeout=10)
    try:
        actual = hub.execute(
            "SELECT content_sha256, title FROM recordings WHERE id=?", (recording_id,)
        ).fetchone()
        expected = hashlib.sha256(b"legacy-text\0" + contents.encode()).hexdigest()
        if actual is None or actual[0] != expected:
            raise RuntimeError(f"RecordHub {recording_id} 内容哈希不符，不能标记成功")
    finally:
        hub.close()
    return recording_id


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", type=pathlib.Path, default=DEFAULT_DB)
    parser.add_argument("--recorderhub", type=pathlib.Path, default=DEFAULT_RECORDERHUB)
    parser.add_argument("--root", type=pathlib.Path, default=DEFAULT_HUB_ROOT)
    parser.add_argument("--limit", type=int, default=5, help="每次最多处理多少堂课")
    parser.add_argument("--apply", action="store_true", help="确认写入两套真实数据库")
    parser.add_argument(
        "--include-partial", action="store_true",
        help="另外导入2026年10月前已确定部分片段永久不可恢复的残存ASR",
    )
    args = parser.parse_args()
    if args.limit < 1 or args.limit > 200:
        parser.error("--limit 必须在1至200之间")
    if not args.db.is_file() or not args.recorderhub.is_file():
        parser.error("ClassFlow SQLite 或 RecorderHub.exe 不存在")
    db = sqlite3.connect(args.db, timeout=20)
    db.row_factory = sqlite3.Row
    try:
        if args.apply:
            init_state(db)
        else:
            exists = db.execute(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='recorderhub_archives'"
            ).fetchone()
            if not exists:
                print("DRY_RUN: RecorderHub 索引表尚未建立，不修改任何文件")
        ready = [(key, tasks, False, 0) for key, tasks in get_ready_lectures(db)]
        if args.include_partial:
            ready.extend(
                (key, tasks, True, failures)
                for key, tasks, failures in get_irrecoverable_partial_lectures(db)
            )
        print(f"RECORDERHUB_READY_LECTURES={len(ready)} APPLY={args.apply}", flush=True)
        completed = 0
        errors = 0
        for key, rows, is_partial, missing in ready:
            contents = render_transcript(key, rows)
            if is_partial:
                contents = (
                    f"⚠ 本课有{missing}段原录播无法获得有效ASR，下面只是残存片段的原文。\n\n"
                    + contents
                )
            checksum = hashlib.sha256(contents.encode()).hexdigest()
            state = None
            if args.apply or db.execute(
                "SELECT 1 FROM sqlite_master WHERE name='recorderhub_archives'"
            ).fetchone():
                state = db.execute(
                    "SELECT status, transcript_sha256, recorderhub_id FROM recorderhub_archives "
                    "WHERE course_key=?", (key,)
                ).fetchone()
            expected_status = "partial" if is_partial else "imported"
            if state and state["status"] == expected_status and state["transcript_sha256"] == checksum:
                continue
            print(
                "PENDING_CLASS",
                rows[0]["date"], rows[0]["course_name"],
                "segments", len(rows),
                "text_chars", len(contents),
                flush=True,
            )
            if not args.apply:
                completed += 1
                if completed >= args.limit:
                    break
                continue
            try:
                id_ = import_text(
                    args.recorderhub, args.root, args.root / "recorderhub.sqlite3",
                    key, rows, contents, partial=is_partial,
                )
                db.execute(
                    """INSERT INTO recorderhub_archives
                       (course_key,recorderhub_id,transcript_sha256,status,audio_status,error,updated_at)
                       VALUES(?,?,? ,?,'awaiting_source',NULL,?)
                       ON CONFLICT(course_key) DO UPDATE SET
                       recorderhub_id=excluded.recorderhub_id,
                       transcript_sha256=excluded.transcript_sha256,
                       status=excluded.status,error=NULL,updated_at=excluded.updated_at""",
                    (key, id_, checksum, expected_status, dt.datetime.now(dt.timezone.utc).isoformat()),
                )
                db.commit()
                completed += 1
                print("RECORDERHUB_IMPORTED", id_, rows[0]["date"], flush=True)
            except Exception as exc:
                errors += 1
                print("RECORDERHUB_IMPORT_ERROR", str(exc)[:240], flush=True)
                db.execute(
                    """INSERT INTO recorderhub_archives
                       (course_key,transcript_sha256,status,audio_status,error,updated_at)
                       VALUES(?,?,'failed','awaiting_source',?,?)
                       ON CONFLICT(course_key) DO UPDATE SET
                       status='failed',error=excluded.error,updated_at=excluded.updated_at""",
                    (key, checksum, str(exc)[:500], dt.datetime.now(dt.timezone.utc).isoformat()),
                )
                db.commit()
            if completed + errors >= args.limit:
                break
        print(f"RESULT imported_or_previewed={completed} errors={errors}", flush=True)
        return 0 if errors == 0 else 2
    finally:
        db.close()


if __name__ == "__main__":
    sys.exit(main())
