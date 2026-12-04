#!/usr/bin/env python3
"""把ClassFlow完整课堂的业务正文统一落到三份Canonical Markdown。

本轮先实现零数据损失的第一阶段：已存在的 merged/course.md 即唯一完整ASR，
同一路径下补 notes.md 与 summary.md（有成功Notes的课程才创建）。
整个过程中绝不把分段45分钟录播误当作各自独立课堂，也不为了凑数
伪造未生成的Notes/摘要。

迁移兼容策略：
1. 只读取SQLite现有的 lecture_notes，复用已有的 course.md，不再复制ASR正文；
2. 通过 SHA-256 保证落盘后的MD与SQLite原文逐字一致（UTF-8无BOM）。
3. 用同目录临时文件 + os.replace 原子写入；已存在但不同内容的文件一律拒绝覆盖；
4. 独立 canonical_markdown_files 索引只保存路径与哈希、不是另一份正文。
5. 后续必须把所有旧读取/Notes重试/邮件/前端依赖切到文件后，才允许清理
   SQLite的长正文、分段JSON与旧manifest；本程序**不执行破坏性清理**。
6. 默认只预览，--apply 才实际写入。
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import sqlite3
import sys

DEFAULT_ROOT = Path(r"D:\AppData\ClassFlow\production")


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def index_schema(db: sqlite3.Connection) -> None:
    db.execute(
        """CREATE TABLE IF NOT EXISTS canonical_markdown_files (
           course_key TEXT NOT NULL,
           kind TEXT NOT NULL CHECK(kind IN ('asr','notes','summary')),
           artifact_path TEXT NOT NULL,
           sha256 TEXT NOT NULL,
           updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
           PRIMARY KEY(course_key,kind)
        )"""
    )
    db.commit()


def valid_path(root: Path, relative: str) -> Path:
    """拒绝越界与绝对路径，文件必须位于 production/data/artifacts 内。"""
    candidate = (root / relative.replace("/", os.sep)).resolve()
    if not candidate.is_relative_to(root.resolve()):
        raise ValueError(f"不可信的存储路径：{relative!r}")
    return candidate


def write_exact(path: Path, body: bytes) -> None:
    """不覆盖冲突内容；文件存在即重新验哈希，绝不隐式改写旧笔记。"""
    if path.exists():
        if sha(path.read_bytes()) != sha(body):
            raise ValueError(f"已经存在内容不同的Markdown，拒绝覆盖：{path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".classflow-new-" + str(os.getpid()))
    try:
        with temporary.open("xb") as out:
            out.write(body)
            out.flush()
            os.fsync(out.fileno())
        os.replace(temporary, path)
        if sha(path.read_bytes()) != sha(body):
            raise IOError(f"写入后SHA256核验失败：{path}")
    finally:
        temporary.unlink(missing_ok=True)


def run(root: Path, apply: bool, limit: int | None) -> dict[str, int]:
    db = sqlite3.connect(root / "data/classflow.db", timeout=25)
    db.row_factory = sqlite3.Row
    artifact_root = (root / "data/artifacts").resolve()
    counts = {"asr_verified": 0, "notes_exported": 0, "summary_exported": 0, "missing_notes": 0}
    try:
        if apply:
            index_schema(db)
        groups = db.execute(
            """SELECT course_key,MIN(merged_markdown_path) AS path,
                    COUNT(DISTINCT merged_markdown_path) AS distinct_paths,
                    SUM(status!='succeeded') AS incomplete
               FROM tasks
               GROUP BY course_key
               ORDER BY MIN(date) ASC"""
        ).fetchall()
        for row in groups:
            if row["incomplete"] or not row["path"] or row["distinct_paths"] != 1:
                continue
            path = valid_path(artifact_root, row["path"])
            if not path.is_file():
                raise FileNotFoundError(f"课程已成功却缺少完整ASR：{path}")
            asr_content = path.read_bytes()
            if not asr_content.strip():
                raise ValueError(f"空白ASR稿：{path}")
            # 部署初期 SQLite 仍有精确的每段ASR。利用它逐段对照唯一课堂总稿，
            # 避免之前多段并发写入的竞态造成“文件虽然存在但遗漏最后45分钟”。
            # 日后若已经按协议压缩掉SQLite段正文，则由已登记的SHA索引
            # 与RecordHub归档回执承担持久校验，不能再强行要求旧字段存在。
            merged_text = asr_content.decode("utf-8")
            for task_id, transcript in db.execute(
                "SELECT id,transcript_text FROM tasks WHERE course_key=?",
                (row["course_key"],),
            ):
                if transcript and (transcript not in merged_text or task_id not in merged_text):
                    raise ValueError(
                        f"课程总稿缺失已成功片段！course_key={row['course_key']!r},"
                        f"task_id={task_id}"
                    )
            records = db.execute(
                "SELECT status,notes_markdown,summary_markdown FROM lecture_notes WHERE course_key=?",
                (row["course_key"],),
            ).fetchall()
            if len(records) > 1:
                raise ValueError("同课程键关联了多个独立课堂Notes，必须先区分场次")
            prepared = [("asr", path, asr_content)]
            if records and records[0]["status"] == "succeeded":
                notes = records[0]["notes_markdown"]
                summary = records[0]["summary_markdown"]
                if not notes or not summary:
                    raise ValueError(f"Notes成功状态但正文不完整：{row['course_key']}")
                prepared.extend([
                    ("notes", path.with_name("notes.md"), notes.encode("utf-8")),
                    ("summary", path.with_name("summary.md"), summary.encode("utf-8")),
                ])
            else:
                counts["missing_notes"] += 1

            for kind, canonical, content in prepared:
                if apply:
                    write_exact(canonical, content)
                    db.execute(
                        """INSERT INTO canonical_markdown_files(course_key,kind,artifact_path,sha256)
                         VALUES (?,?,?,?)
                         ON CONFLICT(course_key,kind) DO UPDATE SET
                         artifact_path=excluded.artifact_path,
                         sha256=excluded.sha256,updated_at=CURRENT_TIMESTAMP""",
                        (row["course_key"], kind,
                         canonical.relative_to(artifact_root).as_posix(), sha(content)),
                    )
                else:
                    print("WOULD_EXPORT", kind, canonical.relative_to(artifact_root), len(content))
                counts[{"asr": "asr_verified", "notes": "notes_exported",
                        "summary": "summary_exported"}[kind]] += 1
            if apply:
                db.commit()
            if limit is not None and counts["asr_verified"] >= limit:
                break
        return counts
    finally:
        db.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT)
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--limit", type=int)
    args = parser.parse_args()
    if args.limit is not None and args.limit <= 0:
        parser.error("--limit应为正整数")
    counts = run(args.root, args.apply, args.limit)
    print("CANONICAL_RESULT", counts, "APPLY", args.apply)
    return 0


if __name__ == "__main__":
    sys.exit(main())
