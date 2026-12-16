import { useEffect, useRef } from 'react';
import { defaultKeymap, history, historyKeymap } from '@codemirror/commands';
import { json } from '@codemirror/lang-json';
import {
  bracketMatching,
  codeFolding,
  ensureSyntaxTree,
  foldEffect,
  foldGutter,
  foldKeymap,
  foldable,
  HighlightStyle,
  syntaxHighlighting,
  unfoldAll,
} from '@codemirror/language';
import { highlightSelectionMatches, openSearchPanel, search, searchKeymap } from '@codemirror/search';
import { Annotation, Compartment, EditorState, type StateEffect } from '@codemirror/state';
import { drawSelection, EditorView, highlightActiveLine, keymap, placeholder as placeholderExt } from '@codemirror/view';
import { tags as t } from '@lezer/highlight';

/** Text that starts like a JSON object or array gets JSON colours and folding. */
export const looksLikeJson = (text: string) => /^\s*[[{]/.test(text);

const jsonColours = HighlightStyle.define([
  { tag: t.propertyName, color: 'var(--j-key)' },
  { tag: t.string, color: 'var(--j-str)' },
  { tag: t.number, color: 'var(--j-num)' },
  { tag: [t.bool, t.null], color: 'var(--j-lit)' },
]);

const theme = EditorView.theme({
  '&': { fontSize: '12px', background: 'var(--bg)', color: 'var(--fg)', flex: '1 1 auto', minHeight: '0' },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { fontFamily: 'var(--mono)', lineHeight: '1.5', overflow: 'auto' },
  '.cm-content': { padding: '6px 0', caretColor: 'var(--fg)' },
  '.cm-line': { padding: '0 8px 0 4px' },
  '.cm-gutters': { background: 'transparent', border: 'none', color: 'var(--muted)' },
  '.cm-foldGutter .cm-gutterElement': { padding: '0 3px 0 5px', cursor: 'pointer', color: 'var(--fg)', fontSize: '18px', lineHeight: '18px' },
  '.cm-foldGutter .cm-gutterElement:hover': { color: 'var(--accent)' },
  '.cm-activeLine': { background: 'color-mix(in srgb, var(--accent) 6%, transparent)' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, .cm-content ::selection': { background: 'var(--sel) !important' },
  '.cm-matchingBracket': { background: 'color-mix(in srgb, var(--accent) 22%, transparent)', outline: 'none' },
  '.cm-foldPlaceholder': { background: 'var(--bg-3)', border: '1px solid var(--border)', color: 'var(--muted)', padding: '0 4px', margin: '0 2px' },
  '.cm-searchMatch': { background: 'color-mix(in srgb, var(--warn) 30%, transparent)' },
  '.cm-searchMatch-selected': { background: 'color-mix(in srgb, var(--warn) 60%, transparent)' },
  '.cm-selectionMatch': { background: 'color-mix(in srgb, var(--accent) 16%, transparent)' },
  '.cm-panels': { background: 'var(--bg-2)', color: 'var(--fg)' },
  '.cm-panels.cm-panels-top': { borderBottom: '1px solid var(--border)' },
  '.cm-panel.cm-search': { padding: '6px 28px 6px 8px', fontSize: '12px' },
  '.cm-panel.cm-search input, .cm-panel.cm-search button, .cm-panel.cm-search label': { fontSize: '12px', margin: '2px 4px 2px 0' },
  '.cm-panel.cm-search .cm-textfield': { background: 'var(--bg)', color: 'var(--fg)', border: '1px solid var(--border)', borderRadius: '4px', padding: '2px 6px' },
  '.cm-panel.cm-search .cm-button': {
    backgroundImage: 'none',
    background: 'var(--bg-3)',
    color: 'var(--fg)',
    border: '1px solid var(--border)',
    borderRadius: '4px',
    padding: '2px 8px',
  },
  '.cm-panel.cm-search .cm-button:active': { backgroundImage: 'none', background: 'var(--sel)' },
  '.cm-panel.cm-search input[type=checkbox]': { verticalAlign: 'middle', marginRight: '3px' },
  '.cm-panel.cm-search button[name=close]': { top: '6px', right: '6px', fontSize: '16px', color: 'var(--muted)' },
  '.cm-placeholder': { color: 'var(--muted)' },
});

/** Folds every object and array inside the root, so the top-level fields show one per line. */
function collapseChildren(view: EditorView) {
  const { state } = view;
  ensureSyntaxTree(state, state.doc.length, 1000);
  const effects: StateEffect<unknown>[] = [];
  let root: { from: number; to: number } | null = null;
  let skipTo = -1;
  for (let n = 1; n <= state.doc.lines; n++) {
    const line = state.doc.line(n);
    if (line.from < skipTo) continue;
    const range = foldable(state, line.from, line.to);
    if (!range) continue;
    if (!root) {
      root = range;
      continue;
    }
    effects.push(foldEffect.of(range));
    skipTo = range.to;
  }
  // A body that is one object with nothing foldable inside: fold the root instead.
  if (!effects.length && root) effects.push(foldEffect.of(root));
  if (effects.length) view.dispatch({ effects });
}

const external = Annotation.define<boolean>();

interface Props {
  value: string;
  /** Leave out for a read-only viewer; it can still be searched and folded. */
  onChange?: (value: string) => void;
  /** JSON colours and folding: on, off, or decided from the text (the default). */
  json?: boolean;
  placeholder?: string;
  /** Minimum height in lines. */
  minLines?: number;
  /** Tools shown left of Find / Collapse / Expand, e.g. a size or a Copy button. */
  tools?: React.ReactNode;
  className?: string;
  'aria-label'?: string;
}

/**
 * A code box for bodies and headers: JSON colours, fold arrows in the gutter, Collapse all / Expand all,
 * and Find (⌘F) with match highlighting. Folded sections open by themselves when a search
 * match lands inside them.
 */
export function CodeEditor({ value, onChange, json: jsonMode, placeholder, minLines = 4, tools, className, 'aria-label': label }: Props) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const lang = useRef(new Compartment());
  const isJson = jsonMode ?? looksLikeJson(value);
  const readOnly = !onChange;

  useEffect(() => {
    const v = new EditorView({
      parent: host.current!,
      state: EditorState.create({
        doc: value,
        extensions: [
          history(),
          drawSelection(),
          readOnly ? [] : bracketMatching(),
          highlightSelectionMatches(),
          codeFolding({ placeholderText: '…' }),
          foldGutter({ openText: '▾', closedText: '▸' }),
          search({ top: true }),
          keymap.of([...searchKeymap, ...foldKeymap, ...historyKeymap, ...defaultKeymap]),
          EditorView.lineWrapping,
          EditorState.readOnly.of(readOnly),
          readOnly ? [] : highlightActiveLine(),
          placeholder ? placeholderExt(placeholder) : [],
          label ? EditorView.contentAttributes.of({ 'aria-label': label }) : [],
          lang.current.of(isJson ? [json(), syntaxHighlighting(jsonColours)] : []),
          theme,
          EditorView.updateListener.of((u) => {
            if (u.docChanged && !u.transactions.some((tr) => tr.annotation(external))) onChangeRef.current?.(u.state.doc.toString());
          }),
        ],
      }),
    });
    view.current = v;
    return () => v.destroy();
    // The editor is made once; value and language changes are pushed in below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [readOnly]);

  // A new value from outside (another flow, "Undo all changes", a reset): replace the text.
  useEffect(() => {
    const v = view.current;
    if (!v) return;
    const current = v.state.doc.toString();
    if (current !== value) v.dispatch({ changes: { from: 0, to: current.length, insert: value }, annotations: external.of(true) });
  }, [value]);

  useEffect(() => {
    view.current?.dispatch({ effects: lang.current.reconfigure(isJson ? [json(), syntaxHighlighting(jsonColours)] : []) });
  }, [isJson]);

  const run = (f: (v: EditorView) => unknown) => () => {
    const v = view.current;
    if (v) f(v);
  };

  return (
    <div className={`code-editor${readOnly ? ' readonly' : ''}${className ? ` ${className}` : ''}`}>
      <div className="code-tools">
        {tools}
        <span className="spacer" />
        <button type="button" className="link" title="Find (⌘F)" onClick={run(openSearchPanel)}>
          Find
        </button>
        {isJson && (
          <>
            <button type="button" className="link" title="Fold every object and list under the top level" onClick={run(collapseChildren)}>
              Collapse all
            </button>
            <button type="button" className="link" title="Unfold everything" onClick={run(unfoldAll)}>
              Expand all
            </button>
          </>
        )}
      </div>
      <div className="code-box" style={{ '--lines': minLines } as React.CSSProperties} ref={host} />
    </div>
  );
}
