/**
 * 这个文件只负责页面级编排：
 *
 * 1. 顶部展示项目定位和当前模式。
 * 2. 负责“任务台 / 课程库”两个主视图切换。
 * 3. 不直接处理复杂的数据抓取，让数据逻辑下沉到各自面板组件里。
 *
 * 这样做的好处是：
 *
 * 1. 页面结构稳定，样式更容易统一维护。
 * 2. 后续如果再增加“系统设置”页，不需要重写现有逻辑。
 */

import { AnimatePresence, motion } from 'motion/react'
import { useState } from 'react'
import { CoursePanel } from './components/CoursePanel'
import { SmartClassSessionCard } from './components/SmartClassSessionCard'
import { SharePage } from './components/SharePage'
import { TaskPanel } from './components/TaskPanel'
import { PushOnboarding } from './components/PushOnboarding'
import './App.css'

type ViewMode = 'tasks' | 'courses'

function App() {
  const [viewMode, setViewMode] = useState<ViewMode>('tasks')
  const isShareView =
    window.location.pathname === '/share' || new URLSearchParams(window.location.search).get('share') === '1'

  if (isShareView) {
    return <SharePage />
  }

  const tabMotionProps = {
    whileHover: { y: -2, scale: 1.015 },
    whileTap: { y: 0, scale: 0.985 },
    transition: { type: 'spring' as const, stiffness: 420, damping: 24 },
  }

  return (
    <div className="shell">
      <PushOnboarding />
      <motion.header
        className="hero"
        initial={{ opacity: 0, y: 18, filter: 'blur(10px)' }}
        animate={{ opacity: 1, y: 0, filter: 'blur(0px)' }}
        transition={{ duration: 0.42, ease: 'easeOut' }}
      >
        <div className="hero__eyebrow">ClassFlow / Windows Daemon</div>
        <div className="hero__content">
          <div>
            <h1>智慧课堂转写任务台</h1>
            <p>
              Windows 自动发现 SmartClass 新录播，按需下载、转写并生成课堂笔记；可实时查看任务进度和课程归档。
            </p>
          </div>
          <div className="hero__badgeList">
            <span>Windows Rust Daemon</span>
            <span>Cloudflare Tunnel</span>
            <span>React 管理台</span>
          </div>
        </div>
      </motion.header>

      <SmartClassSessionCard />

      <nav className="tabBar" aria-label="主视图切换">
        <motion.button
          type="button"
          className={viewMode === 'tasks' ? 'tabBar__button is-active' : 'tabBar__button'}
          onClick={() => setViewMode('tasks')}
          {...tabMotionProps}
        >
          任务台
        </motion.button>
        <motion.button
          type="button"
          className={viewMode === 'courses' ? 'tabBar__button is-active' : 'tabBar__button'}
          onClick={() => setViewMode('courses')}
          {...tabMotionProps}
        >
          课程库
        </motion.button>
      </nav>

      <main className="content">
        <AnimatePresence mode="wait">
          <motion.div
            key={viewMode}
            initial={{ opacity: 0, x: 24, filter: 'blur(8px)' }}
            animate={{ opacity: 1, x: 0, filter: 'blur(0px)' }}
            exit={{ opacity: 0, x: -20, filter: 'blur(6px)' }}
            transition={{ duration: 0.28, ease: 'easeOut' }}
          >
            {viewMode === 'tasks' ? <TaskPanel /> : <CoursePanel />}
          </motion.div>
        </AnimatePresence>
      </main>
    </div>
  )
}

export default App
