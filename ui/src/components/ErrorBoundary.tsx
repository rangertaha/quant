import { Component, type ErrorInfo, type ReactNode } from 'react'

interface Props {
  children: ReactNode
}
interface State {
  error: Error | null
}

/**
 * Catches a render/lifecycle throw from any descendant and shows a recoverable
 * fallback instead of unmounting the whole tree — React's default on an uncaught
 * error, which blanks the terminal. A single bad indicator param or a malformed
 * server payload must degrade to a dismissible message, not kill the app.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    // The UI has no telemetry sink; surface to the console for debugging.
    console.error('Unhandled UI error:', error, info.componentStack)
  }

  render() {
    const { error } = this.state
    if (!error) return this.props.children
    return (
      <div
        role="alert"
        style={{
          display: 'flex',
          flexDirection: 'column',
          gap: 12,
          alignItems: 'flex-start',
          padding: 24,
          font: '13px/1.5 system-ui, sans-serif',
          color: 'var(--text, #e6eaf0)',
        }}
      >
        <strong style={{ fontSize: 15 }}>Something went wrong.</strong>
        <pre
          style={{
            margin: 0,
            padding: 12,
            maxWidth: '100%',
            overflowX: 'auto',
            borderRadius: 6,
            background: 'var(--panel, #1b2531)',
            color: 'var(--text-muted, #93a0b2)',
          }}
        >
          {error.message}
        </pre>
        <button className="btn" onClick={() => this.setState({ error: null })}>
          Dismiss
        </button>
      </div>
    )
  }
}
