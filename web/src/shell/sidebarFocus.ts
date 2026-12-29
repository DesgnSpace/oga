// Moves focus with the sidebar as menus and shortcuts show or hide it.

import type { SidebarController } from "@/state";

const SIDEBAR_SELECTOR = ".task-sidebar";

export function focusTaskList(): void {
  const list = document.getElementById("task-list");
  const row = list?.querySelector<HTMLElement>('[aria-selected="true"]')
    ?? list?.querySelector<HTMLElement>('[tabindex="0"]');
  row?.focus();
}

export function toggleSidebarAndManageFocus(sidebar: SidebarController): void {
  const wasCollapsed = sidebar.snapshot.sidebarCollapsed;
  sidebar.toggleSidebar();
  if (wasCollapsed) {
    requestAnimationFrame(focusTaskList);
    return;
  }
  const active = document.activeElement;
  if (active instanceof HTMLElement && active.closest(SIDEBAR_SELECTOR)) active.blur();
}
