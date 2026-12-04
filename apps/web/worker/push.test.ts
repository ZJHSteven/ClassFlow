import { describe, expect, it } from 'vitest'

import { buildStagePushPayload, dispatchStageEvent, type StageEventWebhookPayload } from './push'

function event(overrides: Partial<StageEventWebhookPayload> = {}): StageEventWebhookPayload {
  return {
    event_key: 'event-1',
    source_kind: 'notes',
    source_id: 'lecture-1',
    stage: 'notes',
    outcome: 'succeeded',
    title: '实验诊断学 · 2026-10-26 08:00-09:40',
    message: '课堂 Notes 已生成并发布到 GitHub',
    payload: {},
    created_at: '2026-10-27T05:04:36Z',
    ...overrides,
  }
}

describe('ClassFlow Web Push', () => {
  it('整堂 Notes 成功应该生成高信号完成通知', () => {
    const payload = buildStagePushPayload(event(), 'https://classflow.zjhstudio.com')
    expect(payload.notification.title).toBe('实验诊断学 · 笔记完成')
    expect(payload.notification.body).toContain('2026-10-26')
    expect(payload.notification.body).not.toContain('GitHub')
    expect(payload.notification.navigate).toContain('source=push')
  })

  it('task 失败通知点击后应该能带回对应任务', () => {
    const payload = buildStagePushPayload(event({
      source_kind: 'task',
      source_id: 'task-404',
      stage: 'downloading',
      outcome: 'failed',
      message: '录播源不存在',
    }), 'https://classflow.zjhstudio.com')

    expect(payload.notification.title).toBe('实验诊断学 · 下载失败')
    expect(payload.notification.body).toContain('资源不存在')
    expect(payload.notification.navigate).toContain('task=task-404')
  })

  it('低信号内部阶段应该在 Worker 第二道门直接静默', async () => {
    const result = await dispatchStageEvent({}, event({
      source_kind: 'task',
      stage: 'transcribing',
      outcome: 'succeeded',
    }))
    expect(result).toMatchObject({
      accepted: true,
      suppressed: true,
      subscriptions: 0,
      sent: 0,
    })
  })

  it('邮件服务确认后才推送最终完成通知', () => {
    const payload = buildStagePushPayload(event({
      source_kind: 'delivery',
      stage: 'email',
      outcome: 'sent',
    }), 'https://classflow.zjhstudio.com')
    expect(payload.notification.title).toBe('实验诊断学 · 笔记完成')
    expect(payload.notification.body).toContain('摘要邮件已发送')
  })

  it('Notes 阶段成功不能当作整堂课最终成功推送', async () => {
    const result = await dispatchStageEvent({}, event())
    expect(result).toMatchObject({ suppressed: true, sent: 0 })
  })

  it('计划课程未完成时应发送告警，而非显示Notes成功', () => {
    const payload = buildStagePushPayload(event({
      source_kind: 'schedule',
      source_id: '2026-11-03:医学统计学',
      stage: 'coverage',
      outcome: 'warning',
    }), 'https://classflow.zjhstudio.com')
    expect(payload.notification.title).toBe('实验诊断学 · 录播缺失')
    expect(payload.notification.body).toContain('未发现预期录播')
  })

  it('524 远程 ASR 错误仅显示阶段与状态码而非冗长说明', () => {
    const payload = buildStagePushPayload(event({
      source_kind: 'task',
      stage: 'uploading_audio',
      outcome: 'failed',
      message: '远端 CapsWriter 提交失败: http=524 <unknown status code>，已累计尝试4次，等待人工检查。',
      payload: { course_name: '神经系统', date: '2026-12-04' },
    }), 'https://classflow.zjhstudio.com')
    expect(payload.notification.title).toBe('神经系统 · 音频提交失败')
    expect(payload.notification.body).toBe('2026-12-04 · HTTP 524 超时')
    expect(payload.notification.body).not.toContain('等待人工检查')
  })
})
