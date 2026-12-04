#!/usr/bin/env python3
"""恢复早期被同名45分钟片段路径覆盖的ASR JSON/Markdown。

旧ClassFlow按时间段给所有segment命名，例如15_30-16_15.json。
若同一课程中存在拆段、试验性新模型或者重转录产生的相同时间范围，
不同任务会写进同一文件。即使SQLite里原始ASR仍然存在，文件却丢了其中
一份。2026-05-29已有2次实际发生的冲突。

本工具以SQLite里每条成功任务的完整JSON作为权威数据：
  - 原文件和SQLite内容相同的那条保持原路径；
  - 其他被覆盖任务重建唯一UUID命名的segment.md和segment.json；
  - 原子校验新文件、SQLite相应索引路径与manifest一致；
  - 不删除或改写已存在的旧文件，也不变动完整课程合并稿；
  - 默认只读审计，--apply才会修复。需要事先备份生产SQLite。
"""

from __future__ import annotations

import argparse
from collections import defaultdict
import datetime as dt
import json
from pathlib import Path
import sqlite3
import os
import sys

ROOT = Path(r"D:\AppData\ClassFlow\production")


def write_new(path: Path, body: bytes) -> None:
    if path.exists():
        existing = path.read_bytes()
        if existing != body:
            raise RuntimeError(f"已经存在不同内容的归档文件，拒绝覆盖: {path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_name(path.name + ".new-" + str(os.getpid()))
    try:
        with temp.open("xb") as stream:
            stream.write(body)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temp, path)
        if path.read_bytes() != body:
            raise RuntimeError("新分段文件验证失败")
    finally:
        temp.unlink(missing_ok=True)


def repair(root: Path, apply: bool) -> tuple[int, int]:
    artifact_root = root / "data/artifacts"
    db = sqlite3.connect(root / "data/classflow.db", timeout=20)
    db.row_factory = sqlite3.Row
    try:
        rows = db.execute(
            """SELECT id,new_id,course_key,semester,course_name,teacher_name,
                      date,start_time,end_time,page_url,mp4_url,transcript_text,
                      transcript_json,segment_json_path,segment_markdown_path,
                      course_manifest_path,status
               FROM tasks
               WHERE status='succeeded' AND transcript_json IS NOT NULL
                 AND segment_json_path IS NOT NULL
               ORDER BY date,start_time,id"""
        ).fetchall()
        paths: dict[str, list[sqlite3.Row]] = defaultdict(list)
        for row in rows:
            paths[row["segment_json_path"]].append(row)
        problematic = [items for items in paths.values() if len(items) > 1]
        repairs = []
        for items in problematic:
            legacy_path = items[0]["segment_json_path"]
            disk_json = json.loads((artifact_root / legacy_path).read_bytes())
            for row in items:
                if json.loads(row["transcript_json"]) == disk_json:
                    continue
                old_json = Path(legacy_path)
                old_md = Path(row["segment_markdown_path"])
                unique_name = old_json.stem + "-restored-" + row["id"]
                json_rel = old_json.with_name(unique_name + ".json").as_posix()
                md_rel = old_md.with_name(unique_name + ".md").as_posix()
                repairs.append((row, json_rel, md_rel))
        print("COLLISION_AUDIT_GROUPS", len(problematic), "RECOVERY_ITEMS", len(repairs), flush=True)
        if not apply:
            for row, jp, _ in repairs:
                print("WOULD_RESTORE", row["date"], row["id"], jp, flush=True)
            return len(problematic), len(repairs)

        manifest_updates: dict[str, list[tuple[str, str, str]]] = defaultdict(list)
        for row, json_rel, md_rel in repairs:
            decoded = json.loads(row["transcript_json"])
            json_body = (json.dumps(decoded, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
            md_body = (
                f"# 单节转写备份（从SQLite原始ASR恢复）\n\n"
                f"- 学期：{row['semester']}\n- 课程：{row['course_name']}\n"
                f"- 老师：{row['teacher_name']}\n- 日期：{row['date']}\n"
                f"- 时间：{row['start_time']} - {row['end_time']}\n"
                f"- NewID：{row['new_id']}\n- 原始任务UUID：{row['id']}\n"
                f"- 修复原因：旧分段文件名只包含起止时间，曾被另一条录播覆盖。\n"
                f"- 复原时间：{dt.datetime.now(dt.timezone.utc).isoformat()}\n\n"
                "## 正文\n\n"
                + (row["transcript_text"] or decoded.get("text_accu", ""))
                + "\n"
            ).encode("utf-8")
            write_new(artifact_root / json_rel, json_body)
            write_new(artifact_root / md_rel, md_body)
            if json.loads((artifact_root / json_rel).read_bytes()) != decoded:
                raise RuntimeError("修复后的新JSON与SQLite原文不一致")
            if row["transcript_text"] and row["transcript_text"] not in (artifact_root / md_rel).read_text(encoding="utf-8"):
                raise RuntimeError("修复后分段Markdown缺少原始ASR")
            manifest_updates[row["course_manifest_path"]].append((row["id"],json_rel,md_rel))
            with db:
                db.execute(
                    """UPDATE tasks SET segment_json_path=?,segment_markdown_path=?
                       WHERE id=? AND segment_json_path=?""",
                    (json_rel, md_rel, row["id"], row["segment_json_path"]),
                )
            print("RESTORED_UNIQUE_SEGMENT", row["id"], flush=True)

        for relative, updates in manifest_updates.items():
            manifest_path = artifact_root / relative
            manifest = json.loads(manifest_path.read_bytes())
            for task_id,json_rel,md_rel in updates:
                matches = [s for s in manifest.get("segments",[]) if s.get("task_id")==task_id]
                if len(matches)!=1:
                    raise RuntimeError("manifest中找不到唯一需要修复的task_id")
                matches[0]["segment_json_path"] = json_rel
                matches[0]["segment_markdown_path"] = md_rel
            # 原始manifest备份保留在同目录、不写回R2，不删除历史备份。
            backup = manifest_path.with_name("manifest.pre-uuid-repair.json")
            if not backup.exists():
                write_new(backup, manifest_path.read_bytes())
            body = (json.dumps(manifest,ensure_ascii=False,indent=2)+"\n").encode("utf-8")
            tmp = manifest_path.with_name("manifest.uuid-repair.new")
            tmp.write_bytes(body)
            os.replace(tmp,manifest_path)
        return len(problematic),len(repairs)
    finally:
        db.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root",type=Path,default=ROOT)
    parser.add_argument("--apply",action="store_true")
    args = parser.parse_args()
    print("COLLISION_REPAIR_RESULT",repair(args.root,args.apply),"APPLY",args.apply)
    return 0


if __name__=="__main__":
    sys.exit(main())
