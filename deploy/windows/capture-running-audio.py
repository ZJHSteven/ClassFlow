#!/usr/bin/env python3
"""ClassFlow迁移批次专用的 M4A 无拷贝保护。

2026-12-05已有15个旧失败任务重新开始下载，但当时运行中的旧版Worker仍会
在ASR完成时直接删除audio.m4a。为了避免又失去可供RecorderHub对齐的音轨，
本工具临时监控这些任务的工作目录，用 NTFS hardlink 把已创建的音轨
关联到持久归档待办目录。

这不会创建视频/音轨第二份数据，硬链接共用相同NTFS数据块；原Worker删除
工作目录以后，归档队列仍可读同一M4A文件。它不会碰RecorderHub主库，
不会把录音标为已经归档，也不会删除任何来源或数据库记录。

仅供迁移旧版本运行时使用。长期可靠逻辑应在Rust Worker提交归档回执前实施。
"""

from __future__ import annotations

import argparse
import datetime as dt
import os
from pathlib import Path
import sqlite3
import time

DEFAULT = Path(r"D:\AppData\ClassFlow\production")


def snapshot_target_ids(db_path: Path) -> set[str]:
    db = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=10)
    try:
        # 这批任务的旧失败计数已在API retry时清零；
        # 通过迁移时间窗和当前queued/running状态确定唯一需要保护的队列。
        return {
            row[0]
            for row in db.execute(
                """SELECT id FROM tasks
                   WHERE date>='2026-11-24' AND status IN ('pending','running')
                   AND mp4_url IS NOT NULL"""
            )
        }
    finally:
        db.close()


def capture_once(source_root: Path, dest_root: Path, ids: set[str]) -> set[str]:
    """原子硬链接；一旦建立，就算原进程清理目录，音频内容仍存在。"""
    dest_root.mkdir(parents=True, exist_ok=True)
    secured = set()
    for task_id in ids:
        source = source_root / task_id / "audio.m4a"
        target = dest_root / f"{task_id}.m4a"
        if target.exists():
            secured.add(task_id)
            continue
        if not source.is_file():
            continue
        try:
            os.link(source, target)
            secured.add(task_id)
            print("M4A_HARDLINK_PRESERVED", task_id, flush=True)
        except FileExistsError:
            secured.add(task_id)
        except OSError as error:
            # 不改用非原子的大文件覆盖复制，避免在FFmpeg尚未完成时复制截断文件。
            print("M4A_LINK_ERROR", task_id, type(error).__name__, flush=True)
    return secured


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=DEFAULT)
    parser.add_argument("--minutes", type=int, default=180)
    parser.add_argument("--interval-seconds", type=float, default=2.0)
    args = parser.parse_args()
    if args.minutes < 1 or args.minutes > 1440:
        parser.error("--minutes must be 1-1440")
    source_root = args.root / "tmp/jobs"
    dest_root = args.root / "data/recorderhub-pending"
    target_ids = snapshot_target_ids(args.root / "data/classflow.db")
    print("CAPTURE_TARGET_COUNT", len(target_ids), flush=True)
    if not target_ids:
        return
    end = time.monotonic() + args.minutes * 60
    saved = set()
    while time.monotonic() < end and len(saved) != len(target_ids):
        saved.update(capture_once(source_root, dest_root, target_ids - saved))
        time.sleep(max(0.5, args.interval_seconds))
    print(
        "CAPTURE_RESULT",
        "protected", len(saved), "target", len(target_ids),
        "finished_at", dt.datetime.now().isoformat(),
        flush=True,
    )


if __name__ == "__main__":
    main()
