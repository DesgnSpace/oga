// Safe `localStorage` access. Keys are what saved preferences already use, so
// renaming one drops the user's choice.

export function readStorage(key: string): string | undefined {
  if (typeof window === "undefined") return undefined;
  try {
    return window.localStorage.getItem(key) ?? undefined;
  } catch {
    return undefined;
  }
}

/** Answers whether the value was kept. */
export function writeStorage(key: string, value: string): boolean {
  if (typeof window === "undefined") return false;
  try {
    window.localStorage.setItem(key, value);
    return true;
  } catch {
    // Storage can be full or unavailable (private browsing, disabled cookies).
    return false;
  }
}
