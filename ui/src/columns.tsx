// Resizable table columns: widths in px, saved per table in localStorage.
import { useState, type PointerEvent as ReactPointerEvent } from 'react';
import { useStoredState } from './api';

const MIN = 40;
const MAX = 1200;
const clamp = (w: number) => Math.round(Math.min(MAX, Math.max(MIN, w)));

/**
 * Column widths for `table`, starting from `defaults`. During a drag only React state
 * changes; the width is saved when the drag ends.
 */
export function useColumnWidths<K extends string>(table: string, defaults: Record<K, number>) {
  const [saved, save] = useStoredState<Partial<Record<K, number>>>(`sim-proxy.columns.${table}`, {});
  const [dragging, setDragging] = useState<{ key: K; width: number }>();
  const width = (key: K) => (dragging?.key === key ? dragging.width : (saved[key] ?? defaults[key]));

  /**
   * Props for a handle that resizes `key`. `side` is the edge of `key`'s header cell the handle
   * sits on: `right` grows the column as the pointer moves right, `left` as it moves left.
   */
  const handle = (key: K, side: 'left' | 'right') => ({
    className: `col-resize col-resize-${side}`,
    title: 'Drag to resize, double-click to reset',
    onPointerDown: (e: ReactPointerEvent<HTMLSpanElement>) => {
      if (e.button !== 0) return;
      e.preventDefault();
      e.stopPropagation();
      const el = e.currentTarget;
      el.setPointerCapture(e.pointerId);
      const startX = e.clientX;
      const startWidth = width(key);
      const sign = side === 'right' ? 1 : -1;
      let latest = startWidth;
      document.body.classList.add('resizing-columns');
      const move = (ev: PointerEvent) => {
        latest = clamp(startWidth + sign * (ev.clientX - startX));
        setDragging({ key, width: latest });
      };
      const up = () => {
        el.removeEventListener('pointermove', move);
        el.removeEventListener('pointerup', up);
        el.removeEventListener('pointercancel', up);
        document.body.classList.remove('resizing-columns');
        setDragging(undefined);
        save({ ...saved, [key]: latest });
      };
      el.addEventListener('pointermove', move);
      el.addEventListener('pointerup', up);
      el.addEventListener('pointercancel', up);
    },
    onDoubleClick: (e: React.MouseEvent) => {
      e.stopPropagation();
      const { [key]: _reset, ...rest } = saved;
      save(rest as Partial<Record<K, number>>);
    },
    onClick: (e: React.MouseEvent) => e.stopPropagation(),
  });

  return { width, handle };
}
