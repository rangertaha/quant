interface Props {
  index: number
  total: number
  playing: boolean
  speed: number
  onPlayPause: () => void
  onStep: (delta: number) => void
  onSpeed: (s: number) => void
  onExit: () => void
}

const SPEEDS = [0.5, 1, 2, 5]

// Bar-replay control strip: step/play through the loaded bars a bar at a time,
// TradingView-style. Pure controls — App owns the replay cursor and slices the
// bar array up to it, so the chart just renders fewer bars.
export function ReplayBar({ index, total, playing, speed, onPlayPause, onStep, onSpeed, onExit }: Props) {
  return (
    <div className="replay-bar">
      <button className="replay-btn" title="Step back" onClick={() => onStep(-1)} disabled={index <= 0}>
        ⏮
      </button>
      <button className="replay-btn primary" title={playing ? 'Pause' : 'Play'} onClick={onPlayPause}>
        {playing ? '⏸' : '▶'}
      </button>
      <button
        className="replay-btn"
        title="Step forward"
        onClick={() => onStep(1)}
        disabled={index >= total - 1}
      >
        ⏭
      </button>

      <div className="replay-speed">
        {SPEEDS.map((s) => (
          <button
            key={s}
            className={`replay-speed-btn ${s === speed ? 'active' : ''}`}
            onClick={() => onSpeed(s)}
          >
            {s}×
          </button>
        ))}
      </div>

      <span className="replay-pos">
        bar {index + 1} / {total}
      </span>

      <button className="replay-btn exit" title="Exit replay" onClick={onExit}>
        ✕
      </button>
    </div>
  )
}
