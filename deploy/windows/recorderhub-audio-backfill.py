#!/usr/bin/env python3
"""把可恢复的历史课堂原音频和真实时间轴补到 RecorderHub。

关键设计：
- 完全使用已有 Windows CapsWriter Gateway HTTP 队列（timestamps=forced），
  而不是再开一个争抢 GPU 的独立推理模型；Gateway 忙时本轮直接退出。
- 每次最多处理一个45分钟片段，处理完进程退出，避免后台常驻大内存。
- RecorderHub import-srt 使用实际 Gateway forced 时间戳，绝不从文本猜时间轴。
- 只有视频源可取时才回收音轨；HTTP404则保留已归档的无时间轴文本，
  并把音轨状态标记unavailable以防无限重试。
- 每片段成功记录 RecorderHub ID + 音轨哈希并核验真实文件后，才清理
  临时 MP4/M4A；失败不改写原来的ClassFlow ASR与 Notes。

同一次课多段录像的RecordHub呈现方式：
一条无时间轴的完整课堂文字索引 + 若干带精确时间轴的音轨片段记录，
它们通过相同的ClassFlow课堂键/日期/课程标签关联，避免把三段45分钟
粗暴拼接并抹掉实际课间间隔。单段课堂则原位升级文字索引为带音频记录。
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import datetime as dt
import hashlib
import math
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

import requests

ROOT = Path(r"D:\AppData\ClassFlow\production")
RECORDERHUB_EXE = Path(r"D:\Workspace\RecorderHub\target\release\recorderhub.exe")
RECORDERHUB_ROOT = Path(r"D:\Recordings\RecorderHub")
GATEWAY_TOKEN = Path(r"D:\App\CapsWriterGateway\gateway.token")
BASE_URL = "http://127.0.0.1:6017"


@contextmanager
def single_audio_backfill(root: Path):
    """Win32内核跨进程锁；手工/Daemon并发启动不能重复导入同一段音轨。

    与仅看.lock文件是否存在相比，内核锁在进程意外退出后自动释放。
    唯一写权限是本机ClassFlow生产根目录，锁内不保存token。
    """
    import msvcrt

    path = root / "tmp/recorderhub-audio-one-process.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a+b") as descriptor:
        descriptor.seek(0)
        try:
            msvcrt.locking(descriptor.fileno(), msvcrt.LK_NBLCK, 1)
        except OSError:
            print("SKIP_AUDIO_ALREADY_RUNNING", flush=True)
            yield False
            return
        try:
            yield True
        finally:
            descriptor.seek(0)
            msvcrt.locking(descriptor.fileno(), msvcrt.LK_UNLCK, 1)


def sha_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def initialize_queue(conn: sqlite3.Connection) -> None:
    """旧生产库也能独立升级；Rust后端新版本采用完全相同的表定义。"""
    conn.execute(
        """CREATE TABLE IF NOT EXISTS recorderhub_audio_queue (
          task_id TEXT PRIMARY KEY, course_key TEXT NOT NULL, audio_path TEXT NOT NULL,
          audio_sha256 TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
          recorderhub_recording_id INTEGER, last_error TEXT,
          attempt_count INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL
        )"""
    )
    # 兼容前期已经由临时捕获/旧源码建立的相同表。
    columns = {row[1] for row in conn.execute("PRAGMA table_info(recorderhub_audio_queue)")}
    if "attempt_count" not in columns:
        conn.execute(
            "ALTER TABLE recorderhub_audio_queue "
            "ADD COLUMN attempt_count INTEGER NOT NULL DEFAULT 0"
        )
    conn.commit()


def local_timestamp() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat()


def candidates(db: sqlite3.Connection, root: Path) -> list[sqlite3.Row]:
    rows = db.execute(
        """SELECT t.id, t.course_key, t.date, t.start_time, t.end_time,
                  t.semester, t.course_name, t.teacher_name, t.mp4_url,
                  t.transcript_text, a.recorderhub_id AS lecture_recording_id,
                  q.audio_path AS queued_audio, q.audio_sha256 AS queued_sha,
                  q.status AS audio_status,
                  q.attempt_count AS attempt_count
           FROM tasks t
           JOIN recorderhub_archives a ON a.course_key=t.course_key AND a.status='imported'
           LEFT JOIN recorderhub_audio_queue q ON q.task_id=t.id
           WHERE t.status='succeeded' AND length(trim(coalesce(t.transcript_text,'')))>0
             AND (q.status IS NULL OR q.status='pending'
                  OR (q.status='retry_waiting' AND q.attempt_count < 3
                      AND q.updated_at <= ?))
             AND t.course_name NOT IN ('SmokeTest', 'Test', 'test')
           ORDER BY t.date DESC, t.start_time, t.id"""
    , ((dt.datetime.now(dt.timezone.utc)-dt.timedelta(hours=6)).isoformat(),)).fetchall()

    # 优先消费实时 ClassFlow Worker 留下的持久M4A，避免它占用磁盘太久。
    def urgency(item: sqlite3.Row) -> tuple[int, str]:
        p = Path(item["queued_audio"] or (root / "data/recorderhub-pending" / f"{item['id']}.m4a"))
        return (0 if p.is_file() else 1, item["date"])

    return sorted(rows, key=urgency)


def gateway_client(token_path: Path, base: str) -> requests.Session:
    client = requests.Session()
    client.trust_env = False  # Windows同机回环，不走系统/Mihomo代理。
    token = token_path.read_text(encoding="utf-8").strip()
    if not token:
        raise RuntimeError("CapsWriter本机Gateway Token为空")
    client.headers.update({"Authorization": "Bearer " + token})
    result = client.get(base + "/healthz", timeout=10)
    result.raise_for_status()
    health = result.json()
    if health.get("queued_jobs", 0) or health.get("running_jobs", 0):
        raise RuntimeError("Gateway正在处理正常ASR任务；历史强制对齐本轮让路")
    return client


def download_video(client: requests.Session, url: str, path: Path) -> bool:
    """一次只下载一个视频，流式写文件，不将MP4整体载入内存。"""
    if not url.startswith("https://") and not url.startswith("http://"):
        return False
    parsed = urlsplit(url)
    if parsed.hostname not in {"tmuvod.smartclass.cn", "tmuvod2.smartclass.cn", "vod.smartclass.cn"}:
        # 只对已确认的SmartClass录播域名开历史恢复下载，不接受任意URL。
        raise ValueError("旧任务的录像URL不是已知SmartClass录播主机")
    # 极其重要：给CapsWriter的Session包含Bearer Token，不能复用它去请求
    # SmartClass或任何其他站点，否则会向第三方发送本机推理服务密钥！
    # 外部HTTP请求必须创建无认证、禁代理的新Session，并拒绝重定向至陌生域名。
    source_session = requests.Session()
    source_session.trust_env = False
    try:
        with source_session.get(url, stream=True, timeout=(15, 120), allow_redirects=False) as response:
            if response.status_code in {404, 410}:
                return False
            if response.is_redirect:
                raise RuntimeError("录像URL发生重定向；需要审查新的SmartClass源站地址")
            response.raise_for_status()
            with path.open("wb") as out:
                for chunk in response.iter_content(256 * 1024):
                    if chunk:
                        out.write(chunk)
    except requests.HTTPError as exc:
        if exc.response is not None and exc.response.status_code in {404, 410}:
            return False
        raise
    if path.stat().st_size < 4096:
        raise RuntimeError("录像下载后文件异常短，不能提取或导入")
    return True


def extract_audio(video: Path, audio: Path) -> None:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("找不到FFmpeg，不能提取SmartClass原始音轨")
    result = subprocess.run(
        [ffmpeg, "-nostdin", "-hide_banner", "-loglevel", "error", "-y",
         "-i", str(video), "-vn", "-c:a", "copy", str(audio)],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300,
    )
    if result.returncode or not audio.exists() or audio.stat().st_size < 4096:
        raise RuntimeError("FFmpeg提取音轨失败: " + result.stderr[-180:])


def submit_and_poll(client: requests.Session, base: str, audio: Path, task_id: str) -> dict:
    """只调用 Gateway 队列，后台仍是唯一GPU worker，绝不在ClassFlow另起模型。"""
    fingerprint = sha_file(audio)
    with audio.open("rb") as source:
        response = client.post(
            base + "/v1/transcriptions",
            params={"timestamps": "forced"},
            data=source,
            headers={
                "Content-Type": "application/octet-stream",
                "X-Filename": audio.name,
                "Idempotency-Key": "classflow-realign-" + task_id + "-" + fingerprint[:20],
            },
            timeout=(10, 90),
        )
    response.raise_for_status()
    job_id = response.json().get("id")
    if not isinstance(job_id, str) or not job_id:
        raise RuntimeError("Gateway没有返回有效的ASR Job ID")
    # 单个45分钟段GPU可能需十几分钟，定时查询不反复提交音频。
    deadline = time.monotonic() + 3600
    while time.monotonic() < deadline:
        job_response = client.get(base + "/v1/transcriptions/" + job_id, timeout=15)
        job_response.raise_for_status()
        job = job_response.json()
        status = job.get("status")
        if status in {"completed", "succeeded"}:
            result = job.get("result")
            if not isinstance(result, dict):
                raise RuntimeError("CapsWriter完成但未返回带时间轴结果")
            return result
        if status == "failed":
            raise RuntimeError("CapsWriter Forced Alignment处理失败: " + str(job.get("error"))[:180])
        time.sleep(10)
    raise TimeoutError("历史Forced Alignment超过1小时，保留M4A供后续恢复")


def cue_time(seconds: float) -> str:
    milliseconds = max(0, round(seconds * 1000))
    hours, rem = divmod(milliseconds, 3_600_000)
    minutes, rem = divmod(rem, 60_000)
    secs, millis = divmod(rem, 1000)
    return f"{hours:02d}:{minutes:02d}:{secs:02d},{millis:03d}"


def result_to_srt(result: dict) -> str:
    """仅用Gateway实际Forced Aligner给出的时间戳构建SRT，不做时间推断。

    每约3秒或60字符形成一条短句，保留强制对齐在真实音频上的时间基准。
    ASR文字可有轻微差别，不用来覆盖ClassFlow完整原文Markdown。
    """
    tokens = result.get("tokens")
    stamps = result.get("timestamps")
    if not isinstance(tokens, list) or not isinstance(stamps, list):
        raise ValueError("Gateway没有时间轴tokens/timestamps数组")
    if len(tokens) != len(stamps) or len(tokens) == 0:
        raise ValueError("Gateway时间轴为空或token数量不匹配")
    values = [float(x) for x in stamps]
    if any(not math.isfinite(x) or x < 0 for x in values):
        raise ValueError("Gateway出现无效时间戳")
    if any(a > b for a, b in zip(values, values[1:])):
        raise ValueError("Gateway时间戳不单调")
    duration = max(float(result.get("duration") or 0), values[-1] + 0.2)
    groups = []
    start = values[0]
    parts: list[str] = []
    for index, token in enumerate(tokens):
        if not isinstance(token, str):
            raise ValueError("非文本token不可写入RecorderHub")
        parts.append(token)
        next_at = values[index + 1] if index + 1 < len(values) else duration
        if next_at - start >= 3 or sum(map(len, parts)) >= 60 or index == len(tokens) - 1:
            text = "".join(parts).strip()
            if text:
                groups.append((start, max(start + 0.08, next_at), text))
            start = next_at
            parts = []
    if not groups:
        raise ValueError("Forced Alignment没有有效文字与时间戳")
    return "\n\n".join(
        f"{index}\n{cue_time(begin)} --> {cue_time(end)}\n{text}"
        for index, (begin, end, text) in enumerate(groups, start=1)
    ) + "\n"


def import_srt(
    cli: Path, root: Path, audio: Path, srt: Path, row: sqlite3.Row,
    parent_id: int | None, fragment_count: int
) -> int:
    title = f"{row['date']} {row['course_name']} · {row['teacher_name']} · {row['start_time']}"
    stamp = f"{row['date']} {row['start_time']}"
    if len(row["start_time"]) == 5:
        stamp += ":00"
    args = [
        str(cli), "--root", str(root), "import-srt", str(audio), str(srt),
        "--source", "classflow_smartclass_audio",
        "--title", title, "--start-at", stamp,
        "--retention-class", "keep",
        "--note", f"ClassFlow课堂键:{row['course_key']}；本段已由CapsWriter Forced Aligner核实时间轴。",
        "--tag", "classflow", "--tag", row["semester"],
        "--tag", row["course_name"], "--tag", "forced-aligned",
    ]
    if fragment_count == 1 and parent_id is not None:
        args.extend(["--upgrade-recording-id", str(parent_id)])
    response = subprocess.run(args, capture_output=True, text=True, encoding="utf-8",
                              errors="replace", timeout=180)
    if response.returncode:
        raise RuntimeError("RecorderHub import-srt失败: " + response.stderr[-240:])
    match = re.search(r"recording_id=(\d+)", response.stdout)
    if not match:
        raise RuntimeError("RecorderHub未返回导入录音ID")
    record_id = int(match.group(1))
    update = subprocess.run(
        [str(cli), "--root", str(root), "recording", "update", str(record_id),
         "--keep-audio", "yes", "--purpose", "大学医学课堂学习"],
        capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60,
    )
    if update.returncode:
        raise RuntimeError("RecorderHub已导入但未确认持久保留音频: " + update.stderr[-140:])
    db = sqlite3.connect(f"file:{root/'recorderhub.sqlite3'}?mode=ro", uri=True)
    try:
        record = db.execute(
            "SELECT audio_path,keep_audio FROM recordings WHERE id=?", (record_id,)
        ).fetchone()
        count = db.execute(
            "SELECT count(*) FROM utterances WHERE recording_id=? AND start_ms IS NOT NULL AND end_ms IS NOT NULL",
            (record_id,),
        ).fetchone()[0]
        if not record or not record[0] or not Path(record[0]).is_file() or not record[1] or count < 1:
            raise RuntimeError("RecorderHub录音或强制时间轴未通过落盘验证，不能删除M4A")
    finally:
        db.close()
    return record_id


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--recorderhub", type=Path, default=RECORDERHUB_EXE)
    parser.add_argument("--hub-root", type=Path, default=RECORDERHUB_ROOT)
    parser.add_argument("--gateway-token", type=Path, default=GATEWAY_TOKEN)
    parser.add_argument("--gateway", default=BASE_URL)
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    with single_audio_backfill(args.root) as acquired:
        if not acquired:
            return 0
        return _run_once(args)


def _run_once(args: argparse.Namespace) -> int:
    """持有本机唯一跨进程锁后，才允许修改补齐队列或提交GPU任务。"""
    db = sqlite3.connect(args.root / "data/classflow.db", timeout=20)
    db.row_factory = sqlite3.Row
    try:
        if args.apply:
            initialize_queue(db)
        else:
            if not db.execute("SELECT 1 FROM sqlite_master WHERE name='recorderhub_audio_queue'").fetchone():
                db.execute(
                    """CREATE TEMP TABLE recorderhub_audio_queue (
                     task_id TEXT, audio_path TEXT, audio_sha256 TEXT,
                     status TEXT, attempt_count INTEGER, updated_at TEXT)"""
                )
        available = candidates(db, args.root)
        print("AUDIO_CANDIDATES", len(available), "APPLY", args.apply, flush=True)
        if not available or not args.apply:
            return 0
        try:
            gateway = gateway_client(args.gateway_token, args.gateway)
        except RuntimeError as exc:
            print("SKIP_GATEWAY_BUSY_OR_MISSING", str(exc)[:160], flush=True)
            return 0
        row = available[0]
        task_id = row["id"]
        spool = args.root / "data/recorderhub-pending" / f"{task_id}.m4a"
        spool.parent.mkdir(parents=True, exist_ok=True)
        print("AUDIO_PROCESS", row["date"], row["course_name"], "task", task_id, flush=True)
        try:
            if not spool.is_file():
                with tempfile.TemporaryDirectory(prefix="classflow-historical-mp4-",
                                                 dir=args.root / "tmp") as temp:
                    video = Path(temp) / "source.mp4"
                    extracted = Path(temp) / "audio.m4a"
                    if not download_video(gateway, row["mp4_url"] or "", video):
                        db.execute(
                            """INSERT INTO recorderhub_audio_queue
                              (task_id,course_key,audio_path,audio_sha256,status,last_error,updated_at)
                              VALUES (?,?, '', '', 'unavailable','录播源已404/410，保留完整文本',?)
                              ON CONFLICT(task_id) DO UPDATE SET status='unavailable',
                              last_error=excluded.last_error,updated_at=excluded.updated_at""",
                            (task_id, row["course_key"], local_timestamp()),
                        )
                        db.commit()
                        print("AUDIO_SOURCE_UNAVAILABLE_TEXT_PRESERVED", task_id, flush=True)
                        return 0
                    extract_audio(video, extracted)
                    # 已确认M4A存在之后删掉临时MP4，维持ClassFlow低磁盘传统。
                    video.unlink(missing_ok=True)
                    os.replace(extracted, spool)
            fingerprint = sha_file(spool)
            if row["queued_sha"] and row["queued_sha"] != fingerprint:
                raise RuntimeError("RecorderHub音轨待办SHA256与磁盘文件不符，不能导入")
            db.execute(
                """INSERT INTO recorderhub_audio_queue
                   (task_id,course_key,audio_path,audio_sha256,status,updated_at)
                   VALUES (?,?,?,?,'pending',?)
                   ON CONFLICT(task_id) DO UPDATE SET
                     audio_path=excluded.audio_path,audio_sha256=excluded.audio_sha256,
                     status='pending',updated_at=excluded.updated_at""",
                (task_id, row["course_key"], str(spool), fingerprint, local_timestamp()),
            )
            db.commit()
            result = submit_and_poll(gateway, args.gateway, spool, task_id)
            srt_text = result_to_srt(result)
            with tempfile.TemporaryDirectory(prefix="classflow-aligned-") as temp:
                srt = Path(temp) / "timeline.srt"
                srt.write_bytes(srt_text.encode("utf-8"))
                fragment_count = db.execute(
                    "SELECT count(*) FROM tasks WHERE course_key=? AND status='succeeded'",
                    (row["course_key"],)
                ).fetchone()[0]
                recorderhub_id = import_srt(
                    args.recorderhub, args.hub_root, spool, srt, row,
                    row["lecture_recording_id"], fragment_count,
                )
            db.execute(
                """UPDATE recorderhub_audio_queue
                   SET status='imported',recorderhub_recording_id=?,last_error=NULL,
                       updated_at=? WHERE task_id=?""",
                (recorderhub_id, local_timestamp(), task_id),
            )
            db.commit()
            spool.unlink(missing_ok=True)
            print("AUDIO_FORCED_ALIGNMENT_IMPORTED", recorderhub_id, task_id, flush=True)
            return 0
        except Exception as exc:
            db.execute(
                """INSERT INTO recorderhub_audio_queue
                   (task_id,course_key,audio_path,audio_sha256,status,
                    last_error,attempt_count,updated_at)
                   VALUES (?,?,?,?,'retry_waiting',?,1,?)
                   ON CONFLICT(task_id) DO UPDATE SET
                     status='retry_waiting',last_error=excluded.last_error,
                     attempt_count=recorderhub_audio_queue.attempt_count+1,
                     updated_at=excluded.updated_at""",
                (task_id, row["course_key"],
                 str(spool) if spool.is_file() else "",
                 sha_file(spool) if spool.is_file() else "",
                 str(exc)[:500], local_timestamp()),
            )
            db.commit()
            print("AUDIO_BACKFILL_FAILED", type(exc).__name__, str(exc)[:220], flush=True)
            # 失败不删M4A，下一次可以继续；不掩盖真正的异常。
            return 2
    finally:
        db.close()


if __name__ == "__main__":
    sys.exit(main())
