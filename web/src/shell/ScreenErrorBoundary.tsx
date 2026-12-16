import { Component, type ErrorInfo, type ReactNode } from "react";

interface Props {
  /** Changes when the user moves to another screen, which clears the error. */
  resetKey: string;
  children: ReactNode;
}

interface State {
  error: Error | null;
  failedAt: string | null;
}

/** One pane that fails to draw shows what went wrong in its place; the rest of the window keeps working. */
export class ScreenErrorBoundary extends Component<Props, State> {
  state: State = { error: null, failedAt: null };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }

  static getDerivedStateFromProps(props: Props, state: State): Partial<State> | null {
    if (state.error === null) return null;
    if (state.failedAt === null) return { failedAt: props.resetKey };
    if (state.failedAt === props.resetKey) return null;
    return { error: null, failedAt: null };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("A screen failed to render", error, info.componentStack);
  }

  private retry = () => this.setState({ error: null, failedAt: null });

  render() {
    if (this.state.error === null) return this.props.children;
    return (
      <div className="app-error" role="alert">
        <h2>This screen couldn&apos;t load</h2>
        <p>{this.state.error.message}</p>
        <button type="button" onClick={this.retry}>Try Again</button>
      </div>
    );
  }
}
