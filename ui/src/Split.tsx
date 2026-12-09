import { Children, useRef, useState, type CSSProperties, type ReactNode } from 'react';

const clampFraction = (f: number, size: number, minPx: number) => {
  const min = Math.min(0.5, minPx / Math.max(size, 1));
  return Math.min(1 - min, Math.max(min, f));
};

interface SplitProps {
  /** Key the size is remembered under. */
  id: string;
  /** The first pane's share, 0–1, before the user drags. */
  initial: number;
  /** `row`: side by side (default). `column`: one above the other. */
  direction?: 'row' | 'column';
  className?: string;
  children: ReactNode;
}

/**
 * Two panes with a draggable divider. The first pane's share is remembered per `id`.
 * Double-click the divider to reset it; arrow keys nudge it.
 */
export function Split({ id, initial, direction = 'row', className = '', children }: SplitProps) {
  const column = direction === 'column';
  const minPx = column ? 80 : 200;
  const key = `sim-proxy.split.${id}`;
  const [fraction, setFraction] = useState(() => {
    const saved = Number(localStorage.getItem(key));
    return saved > 0 && saved < 1 ? saved : initial;
  });
  const ref = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);

  const save = (f: number) => {
    setFraction(f);
    localStorage.setItem(key, String(f));
  };
  const size = () => {
    const rect = ref.current!.getBoundingClientRect();
    return column ? rect.height : rect.width;
  };
  const fromPointer = (e: { clientX: number; clientY: number }) => {
    const rect = ref.current!.getBoundingClientRect();
    const f = column ? (e.clientY - rect.top) / rect.height : (e.clientX - rect.left) / rect.width;
    return clampFraction(f, size(), minPx);
  };

  const [first, second] = Children.toArray(children);
  return (
    <div
      ref={ref}
      className={`split ${direction} ${dragging ? 'dragging' : ''} ${className}`}
      style={{ '--first-grow': fraction, '--second-grow': 1 - fraction, '--min': `${minPx}px` } as CSSProperties}
    >
      {first}
      <div
        className="splitter"
        role="separator"
        aria-orientation={column ? 'horizontal' : 'vertical'}
        aria-valuenow={Math.round(fraction * 100)}
        tabIndex={0}
        title="Drag to resize. Double-click to reset."
        onPointerDown={(e) => {
          e.preventDefault();
          e.currentTarget.setPointerCapture(e.pointerId);
          setDragging(true);
        }}
        onPointerMove={(e) => dragging && setFraction(fromPointer(e))}
        onPointerUp={(e) => {
          if (!dragging) return;
          setDragging(false);
          save(fromPointer(e));
        }}
        onDoubleClick={() => save(initial)}
        onKeyDown={(e) => {
          const [back, forward] = column ? ['ArrowUp', 'ArrowDown'] : ['ArrowLeft', 'ArrowRight'];
          const step = e.key === back ? -0.02 : e.key === forward ? 0.02 : 0;
          if (!step) return;
          e.preventDefault();
          save(clampFraction(fraction + step, size(), minPx));
        }}
      />
      {second}
    </div>
  );
}
