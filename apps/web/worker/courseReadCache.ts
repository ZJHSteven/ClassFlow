import type { R2BucketLike } from './proxy'

/**
 * Private, last-known-good course reading snapshots.
 *
 * This cache is deliberately limited to GETs used by the course library:
 * task processing, SmartClass login, retries, and any writes must still reach
 * the actual backend. The R2 bucket is private and the Worker remains behind
 * the existing Cloudflare Access application.
 */
const PREFIX = '__classflow/course-read-cache/v1/'
const MAX_SNAPSHOT_BYTES = 4 * 1024 * 1024

export function isCacheableCourseRead(request: Request): boolean {
  if (request.method !== 'GET') return false
  const path = new URL(request.url).pathname
  if (path === '/api/v1/courses') return true
  if (/^\/api\/v1\/courses\/[^/]+$/.test(path)) return true
  if (/^\/api\/v1\/courses\/[^/]+\/artifacts\/(course\.md|manifest\.json)$/.test(path)) return true
  return /^\/api\/v1\/courses\/[^/]+\/lectures\/[^/]+\/artifacts\/(asr\.md|notes\.md)$/.test(path)
}

async function snapshotKey(url: URL): Promise<string> {
  // Hash the full URL path and query instead of exposing course names in R2
  // object names or relying on a bounded set of user-entered filters.
  const input = new TextEncoder().encode(url.pathname + url.search)
  const hash = await crypto.subtle.digest('SHA-256', input)
  return PREFIX + Array.from(new Uint8Array(hash), (part) => part.toString(16).padStart(2, '0')).join('')
}

function snapshotHeaders(contentType: string): Headers {
  return new Headers({
    'content-type': contentType,
    'cache-control': 'private, no-store',
    'x-classflow-data-source': 'r2-fallback',
    warning: '110 - "Response is stale"',
  })
}

async function readSnapshot(bucket: R2BucketLike, url: URL): Promise<Response | null> {
  const obj = await bucket.get(await snapshotKey(url))
  if (!obj) return null
  return new Response(await obj.arrayBuffer(), {
    status: 200,
    headers: snapshotHeaders(obj.httpMetadata?.contentType ?? 'application/json; charset=utf-8'),
  })
}

async function readFilteredListFallback(bucket: R2BucketLike, url: URL): Promise<Response | null> {
  if (url.pathname !== '/api/v1/courses' || !url.search) return null
  if ([...url.searchParams.keys()].some((key) => !['semester', 'date', 'course_name'].includes(key))) {
    return null
  }

  const unfilteredUrl = new URL('/api/v1/courses', url.origin)
  const base = await readSnapshot(bucket, unfilteredUrl)
  if (!base) return null
  const courses: unknown = await base.json()
  if (!Array.isArray(courses)) return null
  const semester = url.searchParams.get('semester') || ''
  const date = url.searchParams.get('date') || ''
  const name = (url.searchParams.get('course_name') || '').toLocaleLowerCase()
  const filtered = courses.filter((entry): boolean => {
    if (!entry || typeof entry !== 'object') return false
    const course = entry as Record<string, unknown>
    return (!semester || course.semester === semester)
      && (!date || course.date === date)
      && (!name || (typeof course.course_name === 'string' && course.course_name.toLocaleLowerCase().includes(name)))
  })
  return new Response(JSON.stringify(filtered), {
    status: 200,
    headers: snapshotHeaders('application/json; charset=utf-8'),
  })
}

async function safeFallback(bucket: R2BucketLike | undefined, url: URL): Promise<Response | null> {
  if (!bucket) return null
  try {
    return (await readSnapshot(bucket, url)) ?? (await readFilteredListFallback(bucket, url))
  } catch {
    return null
  }
}

/**
 * Always try the live backend first. On a network failure or backend 5xx,
 * return the latest R2 snapshot if one exists. Never mask a 401/403/404, and
 * never cache a response that is not a successful course JSON/Markdown.
 */
export async function withCourseReadFallback(
  request: Request,
  bucket: R2BucketLike | undefined,
  readLive: () => Promise<Response>,
): Promise<Response> {
  const url = new URL(request.url)
  let result: Response
  try {
    result = await readLive()
  } catch {
    return (await safeFallback(bucket, url))
      ?? new Response(JSON.stringify({ error: '课程后端当前不可用，且没有可读取的 R2 快照。' }), {
        status: 502,
        headers: { 'content-type': 'application/json; charset=utf-8' },
      })
  }

  if (result.status >= 500) {
    return (await safeFallback(bucket, url)) ?? result
  }

  if (result.status === 200 && bucket) {
    try {
      const contentType = result.headers.get('content-type') ?? ''
      if (/application\/json|text\/markdown/i.test(contentType)) {
        const body = await result.clone().arrayBuffer()
        if (body.byteLength <= MAX_SNAPSHOT_BYTES) {
          await bucket.put(await snapshotKey(url), body, {
            httpMetadata: { contentType },
          })
        }
      }
    } catch {
      // A failed R2 write must never make an otherwise healthy live read fail.
    }
  }
  return result
}
