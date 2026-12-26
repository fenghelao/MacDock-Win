import { useSyncExternalStore } from "react";

type PartialState<T> = Partial<T> | ((state: T) => Partial<T>);
type SetState<T> = (partial: PartialState<T>) => void;
type GetState<T> = () => T;

export interface UseStore<T> {
  (): T;
  <U>(selector: (state: T) => U): U;
  getState: GetState<T>;
  setState: SetState<T>;
}

/** Minimal external store built on React/Preact's `useSyncExternalStore`. */
export function create<T extends object>(
  initializer: (set: SetState<T>, get: GetState<T>) => T,
): UseStore<T> {
  const listeners = new Set<() => void>();
  let state: T;

  const getState: GetState<T> = () => state;
  const setState: SetState<T> = (partial) => {
    const patch = typeof partial === "function" ? partial(state) : partial;
    state = Object.assign({}, state, patch);
    for (const listener of listeners) {
      listener();
    }
  };
  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };

  state = initializer(setState, getState);

  function useStore(): T;
  function useStore<U>(selector: (current: T) => U): U;
  function useStore<U>(selector?: (current: T) => U): T | U {
    return useSyncExternalStore(
      subscribe,
      () => (selector ? selector(state) : state),
    );
  }

  return Object.assign(useStore, { getState, setState });
}
