import { Component, StrictMode, type ErrorInfo, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import App from "@/App";
import { applyFont, applyTechnicalDetails, readCachedFont } from "@/appearance";
import { broker } from "@/bridge/client";
import { devTransport } from "@/bridge/devTransport";
import { hasDesktopBridge, setTransport } from "@/bridge/transport";
import { installNativeChrome } from "@/shell/nativeChrome";
import { installOverlayScroll } from "@/ui/overlay-scroll";
import "@/oga.css";
import "./index.css";

class StartupErrorBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error): { error: Error } {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("Desktop app failed to render", error, info.componentStack);
  }

  render() {
    if (this.state.error) {
      return (
        <main className="app-error" role="alert">
          <h2>Oga couldn&apos;t load</h2>
          <p>{this.state.error.message}</p>
          <button type="button" onClick={() => window.location.reload()}>Reload Oga</button>
        </main>
      );
    }
    return this.props.children;
  }
}

function applyPlatformClass(): void {
  const platform = navigator.userAgent.toLowerCase();
  if (platform.includes("mac")) {
    document.documentElement.classList.add("platform-macos");
  }
}

if (import.meta.env.DEV && !hasDesktopBridge()) {
  setTransport(devTransport);
}

applyPlatformClass();
applyFont(readCachedFont());
installNativeChrome();
installOverlayScroll();

const root = document.getElementById("root");
if (!root) throw new Error("Missing #root element");

createRoot(root).render(
  <StartupErrorBoundary>
    <StrictMode>
      <App />
    </StrictMode>
  </StartupErrorBoundary>,
);

void broker.appearance().then((result) => {
  if (!result.ok) return;
  applyFont(result.value.font);
  applyTechnicalDetails(result.value.showTechnicalDetails);
});
