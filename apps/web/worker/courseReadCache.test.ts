import { describe, expect, it, vi } from 'vitest'
import { handleWorkerRequest, type WorkerEnv } from './proxy'
import { isCacheableCourseRead, withCourseReadFallback } from './courseReadCache'

class TestR2 {
  objects = new Map<string, { bytes: Uint8Array; contentType?: string }>()

  async get(key: string) {
    const o = this.objects.get(key)
    return o
      ? {
          httpMetadata: { contentType: o.contentType },
          arrayBuffer: async () => o.bytes.buffer.slice(o.bytes.byteOffset, o.bytes.byteOffset + o.bytes.byteLength),
        }
      : null
  }

  async put(key: string, value: ArrayBuffer, options?: { httpMetadata?: { contentType?: string } }) {
    this.objects.set(key, { bytes: new Uint8Array(value), contentType: options?.httpMetadata?.contentType })
  }

  async delete(key: string) {
    this.objects.delete(key)
  }
}

function json(value: unknown): Response {
  return new Response(JSON.stringify(value), { status: 200, headers: { 'content-type': 'application/json; charset=utf-8' } })
}

describe('course library offline R2 reading', () => {
  it('only snapshots course GETs, never login or writes', () => {
    for (const path of [
      '/api/v1/courses',
      '/api/v1/courses/course%7Ckey',
      '/api/v1/courses/course%7Ckey/artifacts/course.md',
      '/api/v1/courses/course%7Ckey/artifacts/manifest.json',
      '/api/v1/courses/course%7Ckey/lectures/lecture%7Ckey/artifacts/notes.md',
      '/api/v1/courses/course%7Ckey/lectures/lecture%7Ckey/artifacts/asr.md',
    ]) expect(isCacheableCourseRead(new Request('https://example.com' + path))).toBe(true)
    for (const path of ['/api/v1/tasks', '/api/v1/smartclass/login', '/api/v1/courses/course/retry']) {
      expect(isCacheableCourseRead(new Request('https://example.com' + path))).toBe(false)
    }
    expect(isCacheableCourseRead(new Request('https://example.com/api/v1/courses', { method: 'POST' }))).toBe(false)
  })

  it('reads a cached list when backend throws; marks it stale', async () => {
    const bucket = new TestR2()
    const request = new Request('https://worker.example.com/api/v1/courses')
    const list = [{ course_key: 'a', semester: '2026', course_name: '流行病学', date: '2026-11-30' }]
    expect((await withCourseReadFallback(request, bucket, async () => json(list))).status).toBe(200)
    const result = await withCourseReadFallback(request, bucket, async () => { throw new Error('backend offline') })
    expect(result.status).toBe(200)
    expect(result.headers.get('x-classflow-data-source')).toBe('r2-fallback')
    expect(result.headers.get('cache-control')).toBe('private, no-store')
    expect(await result.json()).toEqual(list)
  })

  it('reconstructs filtered course lists from the unfiltered snapshot', async () => {
    const bucket = new TestR2()
    const full = new Request('https://worker.example.com/api/v1/courses')
    const list = [
      { semester: '2026', course_name: '流行病学', date: '2026-11-30' },
      { semester: '2025', course_name: '生理学', date: '2025-01-01' },
    ]
    await withCourseReadFallback(full, bucket, async () => json(list))
    const filtered = new Request('https://worker.example.com/api/v1/courses?semester=2026&course_name=%E6%B5%81%E8%A1%8C')
    const result = await withCourseReadFallback(filtered, bucket, async () => new Response('gateway', { status: 502 }))
    expect(result.status).toBe(200)
    expect(result.headers.get('x-classflow-data-source')).toBe('r2-fallback')
    expect(await result.json()).toEqual([list[0]])
    const invalid = new Request('https://worker.example.com/api/v1/courses?unknown=hello')
    expect((await withCourseReadFallback(invalid, bucket, async () => new Response('gateway', { status: 502 }))).status).toBe(502)
  })

  it('never masks 401 or 404 with stale data', async () => {
    const bucket = new TestR2()
    const request = new Request('https://worker.example.com/api/v1/courses/test')
    await withCourseReadFallback(request, bucket, async () => json({ course_key: 'test' }))
    expect((await withCourseReadFallback(request, bucket, async () => new Response('no', { status: 401 }))).status).toBe(401)
    expect((await withCourseReadFallback(request, bucket, async () => new Response('no', { status: 404 }))).status).toBe(404)
  })

  it('does not cache HTML returned by an expired Access session', async () => {
    const bucket = new TestR2()
    const request = new Request('https://worker.example.com/api/v1/courses')
    await withCourseReadFallback(request, bucket, async () => new Response('<html>login</html>', {
      status: 200,
      headers: { 'content-type': 'text/html' },
    }))
    expect(bucket.objects.size).toBe(0)
    expect((await withCourseReadFallback(request, bucket, async () => new Response('unavailable', { status: 502 }))).status).toBe(502)
  })

  it('serves cached course Markdown and lecture notes even when origin is offline', async () => {
    const bucket = new TestR2()
    const env: WorkerEnv = {
      BACKEND_BASE_URL: 'https://backend.example.com',
      BACKEND_TOKEN: 'token',
      ARTIFACTS: bucket,
      ASSETS: { fetch: vi.fn(async () => new Response('frontend')) },
    }
    const markdown = new Request('https://worker.example.com/api/v1/courses/demo/artifacts/course.md')
    await bucket.put('courses/demo/course.md', new TextEncoder().encode('# 总稿').buffer, {
      httpMetadata: { contentType: 'text/markdown; charset=utf-8' },
    })
    vi.stubGlobal('fetch', vi.fn(async () => json({
      merged_markdown_path: 'courses/demo/course.md',
      manifest_path: null,
    })))
    expect(await (await handleWorkerRequest(markdown, env)).text()).toBe('# 总稿')

    const notes = new Request('https://worker.example.com/api/v1/courses/demo/lectures/one/artifacts/notes.md')
    vi.stubGlobal('fetch', vi.fn(async () => new Response('# 笔记', {
      status: 200,
      headers: { 'content-type': 'text/markdown; charset=utf-8' },
    })))
    expect(await (await handleWorkerRequest(notes, env)).text()).toBe('# 笔记')

    vi.stubGlobal('fetch', vi.fn(async () => { throw new Error('N1 offline') }))
    const fallbackMarkdown = await handleWorkerRequest(markdown, env)
    expect(fallbackMarkdown.status).toBe(200)
    expect(fallbackMarkdown.headers.get('x-classflow-data-source')).toBe('r2-fallback')
    expect(await fallbackMarkdown.text()).toBe('# 总稿')

    const fallbackNotes = await handleWorkerRequest(notes, env)
    expect(fallbackNotes.status).toBe(200)
    expect(fallbackNotes.headers.get('x-classflow-data-source')).toBe('r2-fallback')
    expect(await fallbackNotes.text()).toBe('# 笔记')
  })
})
