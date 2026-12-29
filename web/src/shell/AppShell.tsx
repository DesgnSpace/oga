// The persistent chrome: the task sidebar beside whichever screen the route
// picks.

import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { SidebarController } from "@/state";
import { onEventBatch, onOpenTask } from "@/bridge/events";
import { setTaskNotifications } from "@/bridge/client";
import type { ConnectionState } from "@/state/sidebar-state";
import { loadTaskNotifications } from "@/state/notification-preferences";
import { readStorage, writeStorage } from "@/state/storage";
import { forgetArchivedTaskViews } from "@/state/taskDetail";
import { Home } from "@/screens/home";
import { Sidebar } from "@/screens/sidebar";
import { LoadingState } from "@/components/atoms/ListState";
import { type Route, RouterProvider, handlesClick, routePath, useRouter } from "@/router";
import { Modal } from "@/components/primitives/Modal";
import { ToastViewport } from "@/components/ToastViewport";
import { TitleBar, type TaskTitleBarInfo } from "./TitleBar";
import { toggleSidebarAndManageFocus } from "./sidebarFocus";
import { TaskSwitcher } from "./TaskSwitcher";
import { useCopyOnSelect } from "./useCopyOnSelect";
import { useKeyboardShortcuts } from "./useKeyboardShortcuts";
import { useAppUpdates } from "./useAppUpdates";
import { ScreenErrorBoundary } from "./ScreenErrorBoundary";

const LAST_SELECTED_TASK_KEY = "lastSelectedTask";

const SettingsPage = lazy(() => import("@/screens/settings").then(({ SettingsPage }) => ({ default: SettingsPage })));
const TaskDetailPage = lazy(() => import("@/screens/task/TaskDetail").then(({ TaskDetail }) => ({ default: TaskDetail })));
const IconGallery = lazy(() => import("@/ui/IconGallery").then(({ IconGallery }) => ({ default: IconGallery })));

type MenuCommandsModule = typeof import("./menuCommands");
let menuCommandsModule: Promise<MenuCommandsModule> | undefined;

function loadMenuCommands(): Promise<MenuCommandsModule> {
  return (menuCommandsModule ??= import("./menuCommands"));
}

type IdleWindow = Window & {
  requestIdleCallback?: (callback: () => void, options?: { timeout: number }) => number;
  cancelIdleCallback?: (handle: number) => void;
};

function scheduleMenuCommands(work: () => void): () => void {
  const browserWindow: IdleWindow | undefined = globalThis.window;
  if (browserWindow?.requestIdleCallback) {
    const handle = browserWindow.requestIdleCallback(work, { timeout: 200 });
    return () => browserWindow.cancelIdleCallback?.(handle);
  }
  const handle = globalThis.setTimeout(work, 0);
  return () => globalThis.clearTimeout(handle);
}

function ScreenLoading({ route }: { route: Route }) {
  const label = route.kind === "task" ? "Loading task activity…" : route.kind === "settings" ? "Loading settings…" : "Loading…";
  return (
    <div id="page-title">
      <LoadingState label={label} />
    </div>
  );
}

interface ReplyFocusRequest {
  taskId: string;
  nonce: number;
}

const TaskDetailRoute = memo(function TaskDetailRoute({ taskId, onHeader, focusRequest, onFocusRequestConsumed }: {
  taskId: string;
  onHeader: (info: TaskTitleBarInfo | undefined) => void;
  focusRequest?: ReplyFocusRequest;
  onFocusRequestConsumed: (nonce: number) => void;
}) {
  const [, forceUpdate] = useState(0);
  // Task detail starts its request during render, so read its snapshot again
  // after the subscription effects have been installed.
  useEffect(() => {
    const handle = setTimeout(() => forceUpdate((value) => value + 1), 0);
    return () => clearTimeout(handle);
  }, [taskId]);
  return (
    <TaskDetailPage
      taskId={taskId}
      onHeader={onHeader}
      focusRequest={focusRequest}
      onFocusRequestConsumed={onFocusRequestConsumed}
    />
  );
});

function offlineBannerCopy(connection: ConnectionState): string | undefined {
  switch (connection) {
    case "connecting":
      return "Connecting to Oga…";
    case "reconnecting":
      return "Reconnecting to Oga…";
    case "offline":
      return "Oga is offline. New actions won't save until it's back.";
    case "connected":
      return undefined;
  }
}

function offlineBannerTone(connection: ConnectionState): "neutral" | "danger" {
  return connection === "offline" ? "danger" : "neutral";
}

function OfflineBanner({ connection, onRetry }: { connection: ConnectionState; onRetry: () => void }) {
  const copy = offlineBannerCopy(connection);
  if (!copy) return null;
  return (
    <div className="offline-banner" role="status" data-tone={offlineBannerTone(connection)}>
      <span>{copy}</span>
      <button className="text-button" type="button" onClick={onRetry}>
        Retry
      </button>
    </div>
  );
}

function NotFoundScreen({ onBack }: { onBack: () => void }) {
  return (
    <>
      <p className="eyebrow">Workspace</p>
      <h1 id="page-title" className="page-title">Page not found</h1>
      <a
        className="home-link"
        href="/"
        onClick={(event) => {
          if (!handlesClick(event)) return;
          event.preventDefault();
          onBack();
        }}
      >
        Back to workspace
      </a>
    </>
  );
}

function contentClassName(route: Route): string {
  switch (route.kind) {
    case "task":
      return "app-content app-content-task";
    case "icons":
      return "app-content app-content-icons";
    case "home":
      return "app-content app-content-home";
    default:
      return "app-content";
  }
}

/** Below this width the open sidebar floats over the content instead of
 * taking a column from it. Matches the media query in oga.css. */
const SIDEBAR_FLOAT_QUERY = "(max-width: 900px)";

function subscribeSidebarFloat(listener: () => void): () => void {
  const query = globalThis.matchMedia?.(SIDEBAR_FLOAT_QUERY);
  query?.addEventListener("change", listener);
  return () => query?.removeEventListener("change", listener);
}

function sidebarFloats(): boolean {
  return globalThis.matchMedia?.(SIDEBAR_FLOAT_QUERY).matches ?? false;
}

function isOverlayRoute(route: Route): boolean {
  return route.kind === "settings";
}

function Shell() {
  const { route, navigate, closeSettings, canGoBack, canGoForward, goBack, goForward } = useRouter();
  const sidebarController = useMemo(() => new SidebarController(), []);
  const { updateStatus, checkForUpdates, installUpdate } = useAppUpdates();
  const initialTask = useRef(route.kind === "task" ? route.id : undefined).current;

  // The settings route now opens as a modal over whichever screen was
  // showing, so the content area keeps rendering that screen underneath
  // rather than swapping to settings. A direct load of /settings has no
  // screen underneath, so fall back to the last task the user had open.
  const [underlyingRoute, setUnderlyingRoute] = useState<Route>(() => {
    if (!isOverlayRoute(route)) return route;
    const lastTaskId = readStorage(LAST_SELECTED_TASK_KEY);
    return lastTaskId ? { kind: "task", id: lastTaskId } : { kind: "home" };
  });
  useEffect(() => {
    if (!isOverlayRoute(route)) setUnderlyingRoute(route);
    if (route.kind !== "task") return;
    writeStorage(LAST_SELECTED_TASK_KEY, route.id);
    // A task opened from home, a notification, or history is the one the sidebar marks.
    sidebarController.selectTask(route.id);
  }, [route, sidebarController]);

  const openSettings = useCallback((tab: "workers" | "connections") => navigate({ kind: "settings", tab }), [navigate]);
  const openUsage = useCallback(() => navigate({ kind: "settings", tab: "usage" }), [navigate]);

  const [switcherOpen, setSwitcherOpen] = useState(false);
  const toggleSwitcher = useCallback(() => setSwitcherOpen((open) => !open), []);
  const closeSwitcher = useCallback(() => setSwitcherOpen(false), []);
  // A menu command or a notification can change the screen while the switcher is open.
  useEffect(closeSwitcher, [route, closeSwitcher]);

  const menuContext = { sidebar: sidebarController, route, navigate, checkForUpdates: () => void checkForUpdates(), onFindTask: toggleSwitcher };
  const contextRef = useRef(menuContext);
  contextRef.current = menuContext;

  useEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | undefined;
    const cancel = scheduleMenuCommands(() => {
      void loadMenuCommands().then(({ subscribeMenuCommands }) => {
        if (!active) return;
        unsubscribe = subscribeMenuCommands(() => contextRef.current);
      });
    });
    return () => {
      active = false;
      cancel();
      unsubscribe?.();
    };
  }, []);
  useEffect(() => {
    let active = true;
    const cancel = scheduleMenuCommands(() => {
      void loadMenuCommands().then(({ syncMenuAvailability }) => {
        if (active) syncMenuAvailability(route);
      });
    });
    return () => {
      active = false;
      cancel();
    };
  }, [route]);

  // A notification is raised by the shell, which starts every session
  // notifying; a user who turned it off says so once here.
  useEffect(() => {
    if (!loadTaskNotifications()) void setTaskNotifications(false);
    return onOpenTask((id) => navigate({ kind: "task", id }));
  }, [navigate]);

  // An archived task's remembered scroll position and expansion are of no
  // further use, so drop them rather than let the cache carry them forever.
  useEffect(() => onEventBatch(forgetArchivedTaskViews), []);

  const connection = useSyncExternalStore(
    sidebarController.subscribe.bind(sidebarController),
    () => sidebarController.snapshot.connection,
    () => sidebarController.snapshot.connection,
  );
  const offline = connection !== "connected";
  const handleRetry = useCallback(() => void sidebarController.refresh(), [sidebarController]);
  const handleToggleSidebar = useCallback(() => toggleSidebarAndManageFocus(sidebarController), [sidebarController]);
  useCopyOnSelect();
  useKeyboardShortcuts({ onFindTask: toggleSwitcher, onBack: goBack, onForward: goForward, onSettings: () => navigate({ kind: "settings" }), onUsage: openUsage, onRefresh: handleRetry, onToggleSidebar: handleToggleSidebar });
  const sidebarCollapsed = useSyncExternalStore(
    sidebarController.subscribe.bind(sidebarController),
    () => sidebarController.snapshot.sidebarCollapsed,
    () => sidebarController.snapshot.sidebarCollapsed,
  );
  const narrowWindow = useSyncExternalStore(subscribeSidebarFloat, sidebarFloats, () => false);
  const sidebarFloating = narrowWindow && !sidebarCollapsed;
  const closeFloatingSidebar = useCallback(() => {
    if (sidebarFloating) toggleSidebarAndManageFocus(sidebarController);
  }, [sidebarFloating, sidebarController]);
  const [taskHeader, setTaskHeader] = useState<TaskTitleBarInfo>();
  const [focusRequest, setFocusRequest] = useState<ReplyFocusRequest>();
  const focusRequestNonce = useRef(0);
  useEffect(() => {
    if (focusRequest && (route.kind !== "task" || route.id !== focusRequest.taskId)) setFocusRequest(undefined);
  }, [route, focusRequest]);
  const selectTask = useCallback((id: string) => {
    const nonce = ++focusRequestNonce.current;
    setFocusRequest({ taskId: id, nonce });
    navigate({ kind: "task", id });
    closeFloatingSidebar();
  }, [navigate, closeFloatingSidebar]);
  const consumeFocusRequest = useCallback((nonce: number) => {
    setFocusRequest((current) => current?.nonce === nonce ? undefined : current);
  }, []);
  const titleRoute = underlyingRoute;
  const navigation = useMemo(
    () => ({ canGoBack, canGoForward, onBack: goBack, onForward: goForward }),
    [canGoBack, canGoForward, goBack, goForward],
  );

  return (
    <main className="app-shell" data-route={routePath(route)}>
      <OfflineBanner connection={connection} onRetry={handleRetry} />
      <div className="app-layout">
        <Sidebar
          sidebarController={sidebarController}
          initialTask={initialTask}
          onSelectTask={selectTask}
          onOpenSettings={openSettings}
          navigation={navigation}
        />
        <div className="app-main" onPointerDown={closeFloatingSidebar}>
          <TitleBar
            route={titleRoute}
            sidebarCollapsed={sidebarCollapsed}
            onToggleSidebar={handleToggleSidebar}
            canGoBack={canGoBack}
            canGoForward={canGoForward}
            onBack={goBack}
            onForward={goForward}
            task={taskHeader}
          />
          <section className={contentClassName(underlyingRoute)} aria-labelledby="page-title">
            <ScreenErrorBoundary resetKey={routePath(underlyingRoute)}>
              <Suspense fallback={<ScreenLoading route={underlyingRoute} />}>
                {underlyingRoute.kind === "task" && <TaskDetailRoute
                  taskId={underlyingRoute.id}
                  onHeader={setTaskHeader}
                  focusRequest={focusRequest}
                  onFocusRequestConsumed={consumeFocusRequest}
                />}
                {underlyingRoute.kind === "home" && (
                  <Home sidebarController={sidebarController} onOpenSettings={openSettings} onOpenTask={selectTask} />
                )}
                {underlyingRoute.kind === "icons" && <IconGallery />}
                {underlyingRoute.kind === "not-found" && <NotFoundScreen onBack={() => navigate({ kind: "home" })} />}
              </Suspense>
            </ScreenErrorBoundary>
          </section>
        </div>
      </div>
      <Modal
        open={route.kind === "settings"}
        onClose={() => closeSettings(underlyingRoute)}
        labelledBy="settings-modal-title"
        className="modal-dialog-settings"
        overlayClassName="modal-overlay-settings"
      >
        <ScreenErrorBoundary resetKey={routePath(route)}>
          <Suspense fallback={<ScreenLoading route={route} />}>
            <SettingsPage
              open={route.kind === "settings"}
              offline={offline}
              request={route.kind === "settings" ? route : undefined}
              updateStatus={updateStatus}
              onCheckForUpdates={() => void checkForUpdates()}
              onInstallUpdate={() => void installUpdate()}
            />
          </Suspense>
        </ScreenErrorBoundary>
      </Modal>
      {switcherOpen && (
        <TaskSwitcher
          openTaskId={underlyingRoute.kind === "task" ? underlyingRoute.id : undefined}
          onOpenTask={(id) => {
            closeSwitcher();
            selectTask(id);
          }}
          onClose={closeSwitcher}
        />
      )}
      <ToastViewport />
    </main>
  );
}

export function AppShell() {
  return (
    <RouterProvider>
      <Shell />
    </RouterProvider>
  );
}
