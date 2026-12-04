/**
 * ClassFlow Web Push 服务。
 *
 * 设计目标：
 * 1. 浏览器只负责登记标准 PushSubscription，不接触 VAPID 私钥。
 * 2. ClassFlow backend 继续使用现有 stage_events outbox，并把高信号事件 POST 到 Worker。
 * 3. 正式使用 D1 存储订阅：每个 endpoint 单独 upsert/delete，避免 R2 单 JSON 并发覆盖。
 * 4. 迁移期允许在没有 PUSH_DB 时回退旧 R2；待正式 D1 读写/订阅迁移验收后清除旧路径。
 *
 * Worker 无需在 Windows 常驻；Windows 后端只提交状态事件，由 Cloudflare 推送。
 */
import webpush from 'web-push'

import type { R2BucketLike } from './proxy'

const SUBSCRIPTIONS_KEY = '_system/web-push/subscriptions.v1.json'

export interface PushEnv {
  ARTIFACTS?: R2BucketLike
  PUSH_DB?: D1PushDatabase
  VAPID_PUBLIC_KEY?: string
  VAPID_PRIVATE_KEY?: string
  VAPID_SUBJECT?: string
  CLASSFLOW_PUBLIC_ORIGIN?: string
}

/** D1 绑定的可测试最小接口，开发测试不依赖 Cloudflare 运行时。 */
export interface D1PushDatabase {
  prepare(sql: string): {
    bind(...params: Array<string | number | null>): {
      all<T>(): Promise<{ results: T[] }>
      first<T>(): Promise<T | null>
      run(): Promise<{ meta?: { changes?: number } }>
    }
  }
}

export interface BrowserPushSubscriptionInput {
  endpoint: string
  expirationTime?: number | null
  keys: {
    p256dh: string
    auth: string
  }
}

interface StoredPushSubscription extends BrowserPushSubscriptionInput {
  id: string
  userAgent: string | null
  createdAt: string
  updatedAt: string
}

interface SubscriptionStore {
  version: 1
  subscriptions: StoredPushSubscription[]
}

interface PushRow {
  id: string
  endpoint: string
  p256dh: string
  auth: string
  expiration_time: number | null
  user_agent: string | null
  created_at: string
  updated_at: string
}

export interface StageEventWebhookPayload {
  event_key: string
  source_kind: string
  source_id: string
  stage: string
  outcome: string
  title: string
  message: string
  payload: Record<string, unknown>
  created_at: string
}

interface DeclarativePushPayload {
  web_push: 8030
  app_badge: '1'
  notification: {
    title: string
    body: string
    navigate: string
    silent: false
    tag: string
  }
}

function requireStore(env: PushEnv): R2BucketLike {
  if (!env.ARTIFACTS) throw new Error('ClassFlow Worker 未绑定 ARTIFACTS R2')
  return env.ARTIFACTS
}

function requirePushConfig(env: PushEnv) {
  const publicKey = env.VAPID_PUBLIC_KEY?.trim()
  const privateKey = env.VAPID_PRIVATE_KEY?.trim()
  const subject = env.VAPID_SUBJECT?.trim() || 'https://classflow.zjhstudio.com'
  const publicOrigin = (env.CLASSFLOW_PUBLIC_ORIGIN?.trim() || 'https://classflow.zjhstudio.com')
    .replace(/\/+$/u, '')
  if (!publicKey || !privateKey) throw new Error('ClassFlow Web Push 尚未配置 VAPID')
  return { publicKey, privateKey, subject, publicOrigin }
}

export function getPushPublicConfig(env: PushEnv) {
  return {
    configured: Boolean(env.VAPID_PUBLIC_KEY?.trim() && env.VAPID_PRIVATE_KEY?.trim()),
    publicKey: env.VAPID_PUBLIC_KEY?.trim() ?? null,
  }
}

function assertSubscription(input: BrowserPushSubscriptionInput): void {
  const endpoint = new URL(input.endpoint)
  if (endpoint.protocol !== 'https:') throw new Error('Web Push endpoint 必须使用 HTTPS')
  if (endpoint.username || endpoint.password) throw new Error('Web Push endpoint 不能包含用户凭据')
  if (!input.keys?.p256dh?.trim() || !input.keys?.auth?.trim()) {
    throw new Error('Web Push subscription 缺少 p256dh/auth')
  }
}

async function idForEndpoint(endpoint: string): Promise<string> {
  const digest = new Uint8Array(
    await crypto.subtle.digest('SHA-256', new TextEncoder().encode(endpoint)),
  )
  return `push-${[...digest].map((value) => value.toString(16).padStart(2, '0')).join('')}`
}

async function readStore(env: PushEnv): Promise<SubscriptionStore> {
  if (env.PUSH_DB) {
    // D1 每行保存一个 endpoint，避免两个手机同时登记时整份 JSON 被最后写入者覆盖。
    const result = await env.PUSH_DB.prepare(
      'SELECT id, endpoint, p256dh, auth, expiration_time, user_agent, created_at, updated_at FROM push_subscriptions',
    ).bind().all<PushRow>()
    return {
      version: 1,
      subscriptions: result.results.map(row => ({
        id: row.id,
        endpoint: row.endpoint,
        keys: { p256dh: row.p256dh, auth: row.auth },
        expirationTime: row.expiration_time,
        userAgent: row.user_agent,
        createdAt: row.created_at,
        updatedAt: row.updated_at,
      })),
    }
  }
  const object = await requireStore(env).get(SUBSCRIPTIONS_KEY)
  if (!object) return { version: 1, subscriptions: [] }

  try {
    const raw = new TextDecoder().decode(await object.arrayBuffer())
    const parsed = JSON.parse(raw) as Partial<SubscriptionStore>
    if (parsed.version !== 1 || !Array.isArray(parsed.subscriptions)) {
      return { version: 1, subscriptions: [] }
    }
    return {
      version: 1,
      subscriptions: parsed.subscriptions.filter((item): item is StoredPushSubscription =>
        Boolean(item && typeof item.endpoint === 'string' && item.keys?.p256dh && item.keys?.auth),
      ),
    }
  }
  catch {
    // 损坏的订阅文件不能让整个 ClassFlow Worker 失效；返回空集合后由下一次登记重建。
    return { version: 1, subscriptions: [] }
  }
}

async function writeStore(env: PushEnv, store: SubscriptionStore): Promise<void> {
  const bytes = new TextEncoder().encode(JSON.stringify(store))
  await requireStore(env).put(SUBSCRIPTIONS_KEY, bytes.buffer, {
    httpMetadata: { contentType: 'application/json; charset=utf-8' },
  })
}

export async function upsertPushSubscription(
  env: PushEnv,
  input: BrowserPushSubscriptionInput,
  userAgent?: string | null,
) {
  assertSubscription(input)
  if (env.PUSH_DB) {
    const now = new Date().toISOString()
    const id = await idForEndpoint(input.endpoint)
    // 冲突时不更改 created_at 和 id，避免重新授权时产生重复订阅。
    await env.PUSH_DB.prepare(
      'INSERT INTO push_subscriptions (id, endpoint, p256dh, auth, expiration_time, user_agent, created_at, updated_at) '
      + 'VALUES (?, ?, ?, ?, ?, ?, ?, ?) '
      + 'ON CONFLICT(endpoint) DO UPDATE SET '
      + 'p256dh=excluded.p256dh, auth=excluded.auth, expiration_time=excluded.expiration_time, '
      + 'user_agent=COALESCE(excluded.user_agent, push_subscriptions.user_agent), updated_at=excluded.updated_at',
    ).bind(id, input.endpoint, input.keys.p256dh, input.keys.auth,
      input.expirationTime ?? null, userAgent?.slice(0, 512) ?? null, now, now).run()
    const count = await env.PUSH_DB.prepare('SELECT count(*) AS count FROM push_subscriptions')
      .bind().first<{ count: number }>()
    return { id, subscriptionCount: count?.count ?? 0 }
  }
  const store = await readStore(env)
  const now = new Date().toISOString()
  const existing = store.subscriptions.find((item) => item.endpoint === input.endpoint)
  const id = existing?.id ?? await idForEndpoint(input.endpoint)
  const record: StoredPushSubscription = {
    ...input,
    id,
    userAgent: userAgent?.slice(0, 512) ?? existing?.userAgent ?? null,
    createdAt: existing?.createdAt ?? now,
    updatedAt: now,
  }

  store.subscriptions = [
    ...store.subscriptions.filter((item) => item.endpoint !== input.endpoint),
    record,
  ]
  await writeStore(env, store)
  return { id, subscriptionCount: store.subscriptions.length }
}

export async function deletePushSubscription(env: PushEnv, endpoint: string) {
  if (env.PUSH_DB) {
    const result = await env.PUSH_DB.prepare('DELETE FROM push_subscriptions WHERE endpoint=?')
      .bind(endpoint).run()
    const count = await env.PUSH_DB.prepare('SELECT count(*) AS count FROM push_subscriptions')
      .bind().first<{ count: number }>()
    return { deleted: (result.meta?.changes ?? 0) > 0, subscriptionCount: count?.count ?? 0 }
  }
  const store = await readStore(env)
  const next = store.subscriptions.filter((item) => item.endpoint !== endpoint)
  const deleted = next.length !== store.subscriptions.length
  if (deleted) {
    store.subscriptions = next
    await writeStore(env, store)
  }
  return { deleted, subscriptionCount: next.length }
}

function asWebPushSubscription(record: StoredPushSubscription): webpush.PushSubscription {
  return {
    endpoint: record.endpoint,
    keys: {
      p256dh: record.keys.p256dh,
      auth: record.keys.auth,
    },
  }
}

function trimText(value: string, maxLength: number): string {
  const normalized = value.replace(/\s+/gu, ' ').trim()
  if (normalized.length <= maxLength) return normalized
  return normalized.slice(0, Math.max(0, maxLength - 1)).trimEnd() + '…'
}

/**
 * 个人通知只需要「哪节课、哪个阶段、结果如何」三个变量。
 * 课程名通常是 “实验诊断学 · 2026-10-26 08:00-09:40”，
 * 这里拆出课程名和日期，不再重复冗长的流水线说明与防御性提示。
 */
function pushCourseLabel(event: StageEventWebhookPayload): { course: string, date: string } {
  const courseName = event.payload.course_name
  const raw = typeof courseName === 'string' && courseName.trim()
    ? courseName.trim()
    : event.title.split(/\s*[·｜]\s*/u)[0]?.trim() || '课程'
  const dateValue = event.payload.date
  const date = typeof dateValue === 'string' && /^\d{4}-\d{2}-\d{2}$/u.test(dateValue)
    ? dateValue
    : event.title.match(/\b\d{4}-\d{2}-\d{2}\b/u)?.[0] || ''
  return { course: trimText(raw, 22), date }
}

/**
 * 把网络栈/ASR 的长错误说明压缩成真正需要定位的状态码或原因。
 * 未知错误保留一小段原文，不丢失诊断能力；完整错误仍存于 SQLite 日志。
 */
function shortPushReason(event: StageEventWebhookPayload): string {
  const structured = event.payload.reason
  const source = typeof structured === 'string' && structured.trim()
    ? structured
    : event.message
  const http = source.match(/\b(?:http[\s=:]*)?([45]\d\d)\b/iu)
  if (http) return `HTTP ${http[1]}${/超时|timeout|timed out/iu.test(source) || http[1] === '524' ? ' 超时' : ''}`
  if (/资源不存在|录播源不存在|404|not found/iu.test(source)) return '资源不存在'
  if (/未授权|登录失效|unauthorized|cookie/iu.test(source)) return '登录失效'
  if (/timeout|timed out|超时/iu.test(source)) return '连接超时'
  const cleaned = source
    .replace(/^(?:外部服务错误|内部错误|失败|错误)[：:\s]*/u, '')
    .replace(/^(?:远端\s*)?(?:CapsWriter|ASR)\s*(?:提交|请求|转录)失败[：:\s]*/iu, '')
  return trimText(cleaned || '原因待查', 46)
}

export function buildStagePushPayload(
  event: StageEventWebhookPayload,
  publicOrigin: string,
): DeclarativePushPayload {
  const { course, date } = pushCourseLabel(event)
  const isNotesSuccess =
    event.source_kind === 'notes' && event.stage === 'notes' && event.outcome === 'succeeded'
  const isFailure = event.outcome === 'failed'
  // Notes 完成只代表中间阶段，完整成功应等待邮件服务接受。
  const isEmailAccepted =
    event.source_kind === 'delivery' && event.stage === 'email' && event.outcome === 'sent'
  const isScheduleWarning =
    event.source_kind === 'schedule' && event.stage === 'coverage' && event.outcome === 'warning'

  // 特殊阶段合并成易读名称；用户自己开发的系统不需要“流水线异常”等泛化套话。
  const stageNames: Record<string, string> = {
    downloading: '下载',
    extracting_audio: '提音频',
    uploading_audio: '音频提交',
    transcribing: '转录',
    waiting_remote_asr: '转录',
    remote_asr_queued: '转录',
    storing_artifacts: '保存',
    merging_course: '合并',
    notes: '笔记',
    email: '摘要邮件',
    scan: '录播扫描',
    coverage: '录播',
  }
  const stage = stageNames[event.stage] || trimText(event.stage, 12)
  const outcome = isEmailAccepted || isNotesSuccess ? '完成'
    : isScheduleWarning ? '缺失'
      : isFailure ? '失败' : '更新'
  const finalTitle = `${course} · ${isEmailAccepted ? '笔记' : stage}${outcome}`
  const reason = isEmailAccepted ? '摘要邮件已发送'
    : isNotesSuccess ? '已发布'
      : isScheduleWarning ? '未发现预期录播'
        : isFailure ? shortPushReason(event) : ''
  const finalBody = [date, reason].filter(Boolean).join(' · ')
  const navigate = new URL(publicOrigin + '/')
  navigate.searchParams.set('source', 'push')
  if (event.source_kind === 'task') navigate.searchParams.set('task', event.source_id)

  return {
    web_push: 8030,
    app_badge: '1',
    notification: {
      title: trimText(finalTitle, 46),
      body: trimText(finalBody || '查看任务详情', 65),
      navigate: navigate.toString(),
      silent: false,
      tag: `classflow-${event.event_key}`,
    },
  }
}

function isHighSignalEvent(event: StageEventWebhookPayload): boolean {
  return event.outcome === 'failed'
    || (event.source_kind === 'delivery' && event.stage === 'email' && event.outcome === 'sent')
    || (event.source_kind === 'schedule' && event.stage === 'coverage' && event.outcome === 'warning')
    // 不再对 Notes 中间阶段发“成功”；真正完成的是 email/sent。
}

async function sendPayload(
  record: StoredPushSubscription,
  payload: DeclarativePushPayload,
  env: PushEnv,
) {
  const config = requirePushConfig(env)
  return webpush.sendNotification(
    asWebPushSubscription(record),
    JSON.stringify(payload),
    {
      TTL: 600,
      urgency: 'high',
      vapidDetails: {
        subject: config.subject,
        publicKey: config.publicKey,
        privateKey: config.privateKey,
      },
    },
  )
}

export async function dispatchStageEvent(env: PushEnv, event: StageEventWebhookPayload) {
  // Backend 也会做相同筛选；这里再守一道，避免未来某个旧 backend 把内部 stage 发到手机。
  if (!isHighSignalEvent(event)) {
    return { accepted: true, suppressed: true, subscriptions: 0, sent: 0, failed: 0, dead: 0 }
  }

  const config = requirePushConfig(env)
  const store = await readStore(env)
  const payload = buildStagePushPayload(event, config.publicOrigin)
  const summary = {
    accepted: true,
    suppressed: false,
    subscriptions: store.subscriptions.length,
    sent: 0,
    failed: 0,
    dead: 0,
  }
  const deadEndpoints = new Set<string>()

  for (const subscription of store.subscriptions) {
    try {
      await sendPayload(subscription, payload, env)
      summary.sent += 1
    }
    catch (error) {
      const statusCode = error instanceof webpush.WebPushError ? error.statusCode : 0
      if (statusCode === 404 || statusCode === 410) {
        deadEndpoints.add(subscription.endpoint)
        summary.dead += 1
      }
      else {
        summary.failed += 1
      }
    }
  }

  if (deadEndpoints.size > 0) {
    if (env.PUSH_DB) {
      for (const endpoint of deadEndpoints) {
        // 删除单行而不重新写入订阅全集，不会覆盖并发注册的新设备。
        await env.PUSH_DB.prepare('DELETE FROM push_subscriptions WHERE endpoint=?')
          .bind(endpoint).run()
      }
    } else {
      store.subscriptions = store.subscriptions.filter(
        (item) => !deadEndpoints.has(item.endpoint),
      )
      await writeStore(env, store)
    }
  }

  // 只要还有活订阅但某台设备发送失败，就向 backend 返回失败，让现有 outbox 退避重试。
  if (summary.failed > 0) {
    throw new Error(`Web Push 临时失败：${summary.failed} 个 subscription`)
  }
  return summary
}

export async function sendTestPush(env: PushEnv, endpoint: string) {
  const store = await readStore(env)
  const subscription = store.subscriptions.find((item) => item.endpoint === endpoint)
  if (!subscription) throw new Error('当前浏览器的 Web Push subscription 尚未登记')
  const config = requirePushConfig(env)
  const now = new Date().toISOString()
  const payload = buildStagePushPayload({
    event_key: `push-test-${now}`,
    source_kind: 'notes',
    source_id: 'push-test',
    stage: 'notes',
    outcome: 'succeeded',
    title: 'ClassFlow 通知测试',
    message: 'iOS Web Push 已连接成功。',
    payload: {},
    created_at: now,
  }, config.publicOrigin)
  await sendPayload(subscription, payload, env)
  return { ok: true }
}
