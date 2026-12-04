import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import App from './App'

const fetchMock = vi.fn()
const setIntervalSpy = vi.spyOn(window, 'setInterval')
const downloadedFilenames: string[] = []
const anchorClickSpy = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
  downloadedFilenames.push(this.download)
})
const createObjectUrlSpy = vi.fn(() => 'blob:test')
const revokeObjectUrlSpy = vi.fn()

class MockEventSource {
  static instances: MockEventSource[] = []

  readonly url: string
  readonly listeners = new Map<string, Set<(event: Event) => void>>()
  onopen: ((event: Event) => void) | null = null
  onerror: ((event: Event) => void) | null = null
  isClosed = false

  constructor(url: string | URL) {
    this.url = String(url)
    MockEventSource.instances.push(this)
  }

  addEventListener(type: string, listener: (event: Event) => void) {
    const listeners = this.listeners.get(type) ?? new Set<(event: Event) => void>()
    listeners.add(listener)
    this.listeners.set(type, listeners)
  }

  removeEventListener(type: string, listener: (event: Event) => void) {
    this.listeners.get(type)?.delete(listener)
  }

  emitOpen() {
    this.onopen?.(new Event('open'))
  }

  emitError() {
    this.onerror?.(new Event('error'))
  }

  emitJson(type: string, payload: unknown) {
    const event = new MessageEvent(type, {
      data: JSON.stringify(payload),
    })
    this.listeners.get(type)?.forEach((listener) => listener(event))
  }

  close() {
    this.isClosed = true
  }
}

const taskListPayload = [
  {
    id: 'task-1',
    batch_id: 'batch-1',
    status: 'running',
    stage: 'transcribing',
    semester: '2025-2026-2',
    course_key: '2025-2026-2|2026-03-20|病理学|王老师',
    course_name: '病理学',
    teacher_name: '王老师',
    date: '2026-03-20',
    start_time: '08:00',
    end_time: '08:45',
    last_error: null,
    created_at: '2026-03-22T00:00:00Z',
    updated_at: '2026-03-22T00:00:00Z',
  },
]

const taskDetailPayload = {
  task: {
    id: 'task-1',
    batch_id: 'batch-1',
    status: 'running',
    stage: 'transcribing',
    semester: '2025-2026-2',
    course_key: '2025-2026-2|2026-03-20|病理学|王老师',
    course_name: '病理学',
    teacher_name: '王老师',
    date: '2026-03-20',
    start_time: '08:00',
    end_time: '08:45',
    new_id: '123',
    page_url: 'https://example.test/page',
    mp4_url: 'https://example.test/video.mp4',
    last_error: null,
    segment_markdown_path: 'segments/task-1.md',
    segment_json_path: 'segments/task-1.json',
    created_at: '2026-03-22T00:00:00Z',
    updated_at: '2026-03-22T00:00:00Z',
  },
  events: [],
}

const courseListPayload = [
  {
    course_key: '2025-2026-2|2026-03-20|病理学|王老师',
    semester: '2025-2026-2',
    course_name: '病理学',
    teacher_name: '王老师',
    date: '2026-03-20',
    received_segment_count: 1,
    successful_segment_count: 1,
    has_failed_segment: false,
    merged_markdown_path: 'course.md',
    manifest_path: 'manifest.json',
    updated_at: '2026-03-22T00:00:00Z',
  },
]

const courseDetailPayload = {
  course_key: '2025-2026-2|2026-03-20|病理学|王老师',
  semester: '2025-2026-2',
  course_name: '病理学',
  teacher_name: '王老师',
  date: '2026-03-20',
  received_segment_count: 1,
  successful_segment_count: 1,
  has_failed_segment: false,
  merged_markdown_path: 'course.md',
  manifest_path: 'manifest.json',
  lectures: [
    {
      lecture_key: 'lecture-1',
      start_time: '08:00',
      end_time: '08:45',
      segment_count: 1,
      successful_segment_count: 1,
      transcript_ready: true,
      notes_status: 'succeeded',
      notes_title: '肾功能不全',
      notes_ready: true,
      email_status: 'sent',
      email_error: null,
      notes_last_error: null,
      notes_recovery_kind: null,
      notes_conversation_id: 'conversation-1',
      notes_submitted_at: '2026-03-22T00:00:00Z',
      notes_github_path: '病理学/Notes/1-肾功能不全.md',
      task_ids: ['task-1'],
    },
  ],
  segments: [],
  updated_at: '2026-03-22T00:00:00Z',
}

function emitTaskSnapshot(instance = MockEventSource.instances[MockEventSource.instances.length - 1]) {
  instance.emitOpen()
  instance.emitJson('tasks_snapshot', {
    tasks: taskListPayload,
    generated_at: '2026-03-22T00:00:01Z',
  })
}

/**
 * 回归验证：历史数据库阶段名 uploading_audio 不能泄漏成“跨校园网上传”的旧文案。
 *
 * 服务端仍使用旧枚举名兼容失败恢复状态机，但用户看到的是一项 ASR 转录任务。
 */
function emitLocalAsrSnapshot(instance = MockEventSource.instances[MockEventSource.instances.length - 1]) {
  instance.emitOpen()
  instance.emitJson('tasks_snapshot', {
    tasks: [{ ...taskListPayload[0], stage: 'uploading_audio', progress_percent: 99 }],
    generated_at: '2026-03-22T00:00:01Z',
  })
}

function countTaskListRequests() {
  return fetchMock.mock.calls.filter(([input]) => {
    const requestUrl = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
    return requestUrl === '/api/v1/tasks'
  }).length
}

/**
 * 模拟手机/窄屏环境。
 *
 * responsive detail hook 只依赖 `matchMedia('(max-width: 1100px)')` 的 matches 值；
 * 这里提供最小完整对象，避免测试依赖真实浏览器布局引擎。
 */
function stubCompactLayout() {
  vi.stubGlobal('matchMedia', vi.fn().mockImplementation((query: string) => ({
    matches: query === '(max-width: 1100px)',
    media: query,
    onchange: null,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: vi.fn(),
  })))
  vi.stubGlobal('scrollTo', vi.fn())
  // 让滚动恢复回调在测试断言期间同步完成，避免 afterEach 撤销 scrollTo stub 后
  // jsdom 才异步执行 RAF，从而输出“window.scrollTo not implemented”的假警告。
  vi.stubGlobal('requestAnimationFrame', vi.fn((callback: FrameRequestCallback) => {
    callback(0)
    return 1
  }))
  vi.stubGlobal('cancelAnimationFrame', vi.fn())
}

/**
 * 按 URL 分发假响应，避免使用“第几次 fetch 返回什么”的脆弱写法。
 *
 * React 组件里存在首次加载、详情加载、轮询等多条请求链。
 * 如果测试只靠 `mockResolvedValueOnce()` 排顺序，一旦请求次数或先后顺序改变，
 * 测试就会把“课程列表”错喂给“课程详情”，进而触发类型错误。
 */
function buildMockResponse(input: RequestInfo | URL): Response {
  const requestUrl = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url

  if (requestUrl === '/api/v1/smartclass/auth') {
    return new Response(
      JSON.stringify({
        authenticated: true,
        session_present: true,
        transport: 'direct_http',
      }),
      { status: 200 },
    )
  }

  if (requestUrl.includes('/api/v1/tasks/') && !requestUrl.endsWith('/retry')) {
    return new Response(JSON.stringify(taskDetailPayload), { status: 200 })
  }

  if (requestUrl.includes('/api/v1/tasks')) {
    return new Response(JSON.stringify(taskListPayload), { status: 200 })
  }

  if (requestUrl.includes('/api/v1/courses/') && requestUrl.includes('/artifacts/course.md')) {
    return new Response('# 课程总稿\n\n测试内容', { status: 200 })
  }

  if (requestUrl.includes('/api/v1/courses/') && requestUrl.includes('/lectures/') && requestUrl.endsWith('/artifacts/asr.md')) {
    return new Response('# 完整课堂 ASR\n\n这是测试转写', {
      status: 200,
      headers: { 'Content-Length': '40' },
    })
  }

  if (requestUrl.includes('/api/v1/courses/') && requestUrl.includes('/lectures/') && requestUrl.endsWith('/artifacts/notes.md')) {
    return new Response('# 肾功能不全\n\n这是测试 Notes', {
      status: 200,
      headers: { 'Content-Length': '40' },
    })
  }

  if (requestUrl.includes('/api/v1/courses/')) {
    return new Response(JSON.stringify(courseDetailPayload), { status: 200 })
  }

  if (requestUrl.includes('/api/v1/courses')) {
    return new Response(JSON.stringify(courseListPayload), { status: 200 })
  }

  throw new Error(`测试未覆盖的请求地址：${requestUrl}`)
}

describe('App', () => {
  beforeEach(() => {
    fetchMock.mockReset()
    setIntervalSpy.mockClear()
    anchorClickSpy.mockClear()
    downloadedFilenames.length = 0
    createObjectUrlSpy.mockClear()
    revokeObjectUrlSpy.mockClear()
    MockEventSource.instances.length = 0
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => buildMockResponse(input))
    vi.stubGlobal('fetch', fetchMock)
    vi.stubGlobal('EventSource', MockEventSource)
    Object.defineProperty(URL, 'createObjectURL', {
      configurable: true,
      writable: true,
      value: createObjectUrlSpy,
    })
    Object.defineProperty(URL, 'revokeObjectURL', {
      configurable: true,
      writable: true,
      value: revokeObjectUrlSpy,
    })
  })

  afterEach(() => {
    cleanup()
    vi.unstubAllGlobals()
  })

  it('本机ASR请求在任务台只显示转录，不显示旧音频上传标签', async () => {
    render(<App />)
    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    emitLocalAsrSnapshot()
    await waitFor(() => {
      expect(screen.getByText('ASR 转录')).toBeInTheDocument()
    })
    expect(screen.queryByText('上传音频')).not.toBeInTheDocument()
    expect(screen.queryByText('上传进度')).not.toBeInTheDocument()
  })

  it('首页只展示Windows自动采集和按需Worker，不再宣传旧油猴/N1方案', async () => {
    render(<App />)
    expect(screen.getByText('ClassFlow / Windows Daemon')).toBeInTheDocument()
    expect(screen.getByText(/Windows 自动发现 SmartClass 新录播/)).toBeInTheDocument()
    expect(screen.queryByText(/油猴脚本|N1 会每 10 分钟|Windows 浏览器桥/)).not.toBeInTheDocument()
  })

  it('后端课程库离线时直接从 GitHub 已发布笔记阅读，恢复后可回到完整课程库', async () => {
    let backendOnline = false
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const requestUrl = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
      if (requestUrl.startsWith('/api/v1/courses') && !backendOnline) {
        return new Response('temporary backend error', { status: 502 })
      }
      if (requestUrl === '/public/notes/tree') {
        return new Response(JSON.stringify({
          files: [{
            course: '流行病学',
            kind: 'Notes',
            name: '11.30-病例对照.md',
            path: '流行病学/Notes/11.30-病例对照.md',
          }],
        }), { status: 200 })
      }
      if (requestUrl.startsWith('/public/notes/file?')) {
        return new Response('# 病例对照研究\nGitHub 原始笔记内容', { status: 200 })
      }
      return buildMockResponse(input)
    })

    render(<App />)
    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByText(/已切换到 GitHub 已发布笔记/)).toBeInTheDocument()
    })
    expect((await screen.findAllByText('流行病学')).length).toBeGreaterThan(0)
    await waitFor(() => {
      expect(document.querySelector('.sharePreview')?.textContent).toContain('GitHub 原始笔记内容')
    })
    expect(fetchMock.mock.calls.some(([input]) => String(input) === '/public/notes/tree')).toBe(true)

    backendOnline = true
    fireEvent.click(screen.getByRole('button', { name: '重新连接完整课程库' }))
    await waitFor(() => {
      expect(screen.getByText('课程 ASR 与 Notes')).toBeInTheDocument()
      expect(screen.queryByText(/已切换到 GitHub 已发布笔记/)).not.toBeInTheDocument()
    })
  })

  it('应该渲染任务列表并切换到课程库', async () => {
    render(<App />)

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    emitTaskSnapshot()

    await waitFor(() => {
      expect(screen.getAllByText('病理学').length).toBeGreaterThan(0)
    })

    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByText('课程 ASR 与 Notes')).toBeInTheDocument()
    })
  })

  it('SmartClass Session 失效后应该能获取验证码并重新登录', async () => {
    let loggedIn = false
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const requestUrl = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
      if (requestUrl === '/api/v1/smartclass/auth') {
        return new Response(
          JSON.stringify({
            authenticated: loggedIn,
            session_present: loggedIn,
            transport: 'direct_http',
            reason: loggedIn ? undefined : 'SmartClass Session 已过期，需要重新登录',
          }),
          { status: 200 },
        )
      }
      if (requestUrl === '/api/v1/smartclass/captcha') {
        return new Response(
          JSON.stringify({
            verify_code_id: 'captcha-id-1',
            image_data_url: 'data:image/png;base64,ZmFrZQ==',
          }),
          { status: 200 },
        )
      }
      if (requestUrl === '/api/v1/smartclass/login' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as Record<string, string>
        expect(body).toMatchObject({
          username: 'student-1',
          password: 'secret-in-memory',
          verify_code: 'ABCD',
          verify_code_id: 'captcha-id-1',
        })
        loggedIn = true
        return new Response(JSON.stringify({ authenticated: true }), { status: 200 })
      }
      return buildMockResponse(input)
    })

    render(<App />)

    await waitFor(() => {
      expect(screen.getByText('SmartClass 需要登录')).toBeInTheDocument()
    })
    fireEvent.click(screen.getByRole('button', { name: '获取验证码' }))
    await waitFor(() => {
      expect(screen.getByAltText('SmartClass 图形验证码')).toBeInTheDocument()
    })

    fireEvent.change(screen.getByLabelText('SmartClass 用户名'), {
      target: { value: 'student-1' },
    })
    fireEvent.change(screen.getByLabelText('密码'), {
      target: { value: 'secret-in-memory' },
    })
    fireEvent.change(screen.getByLabelText('验证码'), {
      target: { value: 'ABCD' },
    })
    fireEvent.click(screen.getByRole('button', { name: '登录并恢复自动采集' }))

    await waitFor(() => {
      expect(screen.getByText('SmartClass 已登录')).toBeInTheDocument()
    })
    expect(screen.queryByLabelText('密码')).not.toBeInTheDocument()
  })

  it('不应该使用定时轮询，而应该提供手动刷新入口', async () => {
    render(<App />)

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    emitTaskSnapshot()

    await waitFor(() => {
      expect(screen.getAllByRole('button', { name: '重连任务流' }).length).toBeGreaterThan(0)
    })

    expect(setIntervalSpy).not.toHaveBeenCalledWith(expect.any(Function), 5000)
    expect(setIntervalSpy).not.toHaveBeenCalledWith(expect.any(Function), 8000)
    expect(MockEventSource.instances[0]?.url).toContain('/api/v1/tasks/stream')

    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByRole('button', { name: '刷新课程库' })).toBeInTheDocument()
    })

    expect(setIntervalSpy).not.toHaveBeenCalledWith(expect.any(Function), 5000)
    expect(setIntervalSpy).not.toHaveBeenCalledWith(expect.any(Function), 8000)
  })

  it('课程库应该提供唯一ASR、清单、Notes与课后摘要下载按钮', async () => {
    render(<App />)

    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByRole('button', { name: '下载课程 ASR' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '下载课程清单' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '下载 Notes' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '下载课后摘要' })).toBeInTheDocument()
      expect(screen.queryByRole('button', { name: '下载 ASR' })).not.toBeInTheDocument()
      expect(screen.queryByRole('button', { name: '查看 ASR' })).not.toBeInTheDocument()
    }, { timeout: 3_000 })
  })

  it('课程库应该用课程 ASR / Notes 双视图切换预览', async () => {
    render(<App />)

    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByRole('tab', { name: '课程 ASR' })).toHaveAttribute('aria-selected', 'true')
    })

    fireEvent.click(screen.getByRole('tab', { name: 'Notes' }))

    await waitFor(() => {
      expect(document.querySelector('.markdownPreview')?.textContent).toContain('这是测试 Notes')
      expect(screen.getByRole('tab', { name: 'Notes' })).toHaveAttribute('aria-selected', 'true')
    })
  })

  it('任务台应该提供任务级下载按钮', async () => {
    render(<App />)

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    emitTaskSnapshot()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: '下载任务快照' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: '下载事件日志' })).toBeInTheDocument()
    })
  })

  it('任务台应该以 SSE 首帧加载列表，不应该额外请求普通任务列表', async () => {
    render(<App />)

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBe(1)
    })
    emitTaskSnapshot()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: '下载任务快照' })).toBeInTheDocument()
    })

    expect(countTaskListRequests()).toBe(0)

    fireEvent.click(screen.getByRole('button', { name: '重连任务流' }))

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBe(2)
    })
    emitTaskSnapshot()

    expect(countTaskListRequests()).toBe(0)
  })

  it('任务台在 SSE 不可用时应该只退回一次 HTTP 列表兜底', async () => {
    vi.stubGlobal('EventSource', undefined)

    render(<App />)

    await waitFor(() => {
      expect(screen.getByRole('button', { name: '下载任务快照' })).toBeInTheDocument()
    })

    expect(countTaskListRequests()).toBe(1)
  })

  it('课程总稿已经预览后，再下载不应该重复请求同一份 Markdown', async () => {
    render(<App />)

    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getByText('已加载')).toBeInTheDocument()
    })

    fetchMock.mockClear()

    fireEvent.click(screen.getByRole('button', { name: '下载课程 ASR' }))

    await waitFor(() => {
      expect(anchorClickSpy).toHaveBeenCalled()
    })

    expect(fetchMock).not.toHaveBeenCalled()
    expect(downloadedFilenames[downloadedFilenames.length - 1]).toBe('3.20-病理学-王老师.md')
  })

  it('手机端任务列表点击后应该进入独立详情，并能通过 popstate 回到列表', async () => {
    stubCompactLayout()
    const pushStateSpy = vi.spyOn(window.history, 'pushState')

    render(<App />)

    await waitFor(() => {
      expect(MockEventSource.instances.length).toBeGreaterThan(0)
    })
    emitTaskSnapshot()

    await waitFor(() => {
      expect(screen.getAllByRole('row').length).toBeGreaterThanOrEqual(2)
    })

    const panelGrid = document.querySelector('.panel__grid')
    expect(panelGrid).toHaveClass('panel__grid--list-page')

    fireEvent.click(screen.getAllByRole('row')[1])

    await waitFor(() => {
      expect(panelGrid).toHaveClass('panel__grid--detail-page')
      expect(document.querySelector('.mobileDetailBack')?.textContent).toContain('返回任务队列')
    })
    expect(pushStateSpy).toHaveBeenCalledTimes(1)

    window.dispatchEvent(new PopStateEvent('popstate'))

    await waitFor(() => {
      expect(panelGrid).toHaveClass('panel__grid--list-page')
    })
    pushStateSpy.mockRestore()
  })

  it('手机端课程库点击后应该进入独立详情，并能通过 popstate 回到课程列表', async () => {
    stubCompactLayout()
    const pushStateSpy = vi.spyOn(window.history, 'pushState')

    render(<App />)
    fireEvent.click(screen.getAllByRole('button', { name: '课程库' })[0])

    await waitFor(() => {
      expect(screen.getAllByRole('row').length).toBeGreaterThanOrEqual(2)
    })

    const panelGrid = document.querySelector('.panel__grid')
    expect(panelGrid).toHaveClass('panel__grid--list-page')

    fireEvent.click(screen.getAllByRole('row')[1])

    await waitFor(() => {
      expect(panelGrid).toHaveClass('panel__grid--detail-page')
      expect(document.querySelector('.mobileDetailBack')?.textContent).toContain('返回课程库')
    })
    expect(pushStateSpy).toHaveBeenCalledTimes(1)

    window.dispatchEvent(new PopStateEvent('popstate'))

    await waitFor(() => {
      expect(panelGrid).toHaveClass('panel__grid--list-page')
    })
    pushStateSpy.mockRestore()
  })
})
