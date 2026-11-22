import { createContext } from "preact";
import { useCallback, useContext, useEffect, useRef, useState } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { Modal } from "./Modal";

export interface ConfirmOptions {
  title: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
  /** Information only: hide the cancel button (resolves true either way). */
  alert?: boolean;
}

export interface PromptOptions extends ConfirmOptions {
  placeholder?: string;
  initial?: string;
  required?: boolean;
  multiline?: boolean;
}

interface DialogApi {
  /** Resolves true on confirm, false on cancel/Esc/backdrop. */
  confirm: (opts: ConfirmOptions) => Promise<boolean>;
  /** Resolves the entered text on confirm, or null on cancel. */
  prompt: (opts: PromptOptions) => Promise<string | null>;
}

const DialogContext = createContext<DialogApi | null>(null);

/** Access the app's confirm/prompt dialogs. Must be under `DialogProvider`. */
export function useDialogs(): DialogApi {
  const api = useContext(DialogContext);
  if (!api) throw new Error("useDialogs must be used within <DialogProvider>");
  return api;
}

type State =
  | { kind: "confirm"; opts: ConfirmOptions }
  | { kind: "prompt"; opts: PromptOptions; value: string }
  | null;

/** Provides promise-based confirm/prompt dialogs rendered as in-app modals. */
export function DialogProvider({ children }: { children: ComponentChildren }) {
  const [state, setState] = useState<State>(null);
  const resolver = useRef<((v: boolean | string | null) => void) | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | HTMLInputElement | null>(null);

  const settle = useCallback((result: boolean | string | null) => {
    const resolve = resolver.current;
    resolver.current = null;
    setState(null);
    resolve?.(result);
  }, []);

  const confirm = useCallback(
    (opts: ConfirmOptions) =>
      new Promise<boolean>((resolve) => {
        resolver.current = resolve as (v: boolean | string | null) => void;
        setState({ kind: "confirm", opts });
      }),
    []
  );

  const prompt = useCallback(
    (opts: PromptOptions) =>
      new Promise<string | null>((resolve) => {
        resolver.current = resolve as (v: boolean | string | null) => void;
        setState({ kind: "prompt", opts, value: opts.initial ?? "" });
      }),
    []
  );

  // Focus the input (prompt) when a dialog opens.
  useEffect(() => {
    if (state?.kind === "prompt") inputRef.current?.focus();
  }, [state?.kind]);

  const api: DialogApi = { confirm, prompt };

  let modal = null;
  if (state) {
    const { opts } = state;
    const isPrompt = state.kind === "prompt";
    const value = isPrompt ? (state as { value: string }).value : "";
    const blocked = isPrompt && (opts as PromptOptions).required === true && !value.trim();

    const onConfirm = () => {
      if (blocked) return;
      settle(isPrompt ? value.trim() : true);
    };
    const onCancel = () => settle(isPrompt ? null : false);

    const footer = (
      <>
        {!(opts as ConfirmOptions).alert && (
          <button class="ghost" onClick={onCancel}>
            {opts.cancelLabel ?? "Cancel"}
          </button>
        )}
        <button
          class={opts.danger ? "primary danger" : "primary"}
          disabled={blocked}
          onClick={onConfirm}
        >
          {opts.confirmLabel ?? "OK"}
        </button>
      </>
    );

    modal = (
      <Modal open title={opts.title} onCancel={onCancel} footer={footer}>
        <p class="modal-message">{opts.message}</p>
        {isPrompt &&
          ((opts as PromptOptions).multiline !== false ? (
            <textarea
              ref={(el) => { inputRef.current = el; }}
              class="modal-input"
              rows={3}
              placeholder={(opts as PromptOptions).placeholder ?? ""}
              value={value}
              onInput={(e) =>
                setState({ ...state, value: (e.target as HTMLTextAreaElement).value })
              }
              onKeyDown={(e) => {
                if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                  e.preventDefault();
                  onConfirm();
                }
              }}
            />
          ) : (
            <input
              ref={(el) => { inputRef.current = el; }}
              class="modal-input"
              type="text"
              placeholder={(opts as PromptOptions).placeholder ?? ""}
              value={value}
              onInput={(e) =>
                setState({ ...state, value: (e.target as HTMLInputElement).value })
              }
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  onConfirm();
                }
              }}
            />
          ))}
      </Modal>
    );
  }

  return (
    <DialogContext.Provider value={api}>
      {children}
      {modal}
    </DialogContext.Provider>
  );
}
