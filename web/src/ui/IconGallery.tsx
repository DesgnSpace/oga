import type { CSSProperties } from "react";
import { iconRegistry, DisclosureIcon, DiffMarkIcon, ICON_SIZE } from "./icons";

const STEPS = Object.entries(ICON_SIZE);
const CARD: CSSProperties = { border: "1px solid #e8e8e8", borderRadius: 10, padding: 12, display: "flex", flexDirection: "column", gap: 8 };
const CARD_NAME: CSSProperties = { fontSize: "var(--text-sm)", fontWeight: 600, opacity: 0.7 };
const ROW: CSSProperties = { display: "flex", alignItems: "center", gap: 16, flexWrap: "wrap" };
const SAMPLE: CSSProperties = { display: "inline-flex", alignItems: "center", gap: 6, fontSize: "var(--text-md)" };

export function IconGallery() {
  return (
    <div style={{ padding: 24, fontFamily: "system-ui, sans-serif" }}>
      <h1 style={{ fontSize: "var(--text-lg)", fontWeight: 600, marginBottom: 8 }}>
        Icons — {STEPS.map(([step, size]) => `${step} ${size}`).join(", ")}
      </h1>
      <p style={{ opacity: 0.6, marginBottom: 20, fontSize: "var(--text-base)" }}>
        Phosphor Light on a 256-unit grid, filled outline paths, currentColor.
      </p>
      <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(220px, 1fr))", gap: 12 }}>
        {iconRegistry.map(({ name, Component }) => (
          <div key={name} style={CARD}>
            <span style={CARD_NAME}>{name}</span>
            <div style={ROW}>
              {STEPS.map(([step, size]) => (
                <span key={step} style={SAMPLE}>
                  <Component size={size} /> {size}
                </span>
              ))}
            </div>
          </div>
        ))}
        <div style={CARD}>
          <span style={CARD_NAME}>DisclosureIcon (closed/open)</span>
          <div style={ROW}>
            <span style={SAMPLE}><DisclosureIcon open={false} /> closed</span>
            <span style={SAMPLE}><DisclosureIcon open={true} /> open</span>
          </div>
        </div>
        <div style={CARD}>
          <span style={CARD_NAME}>DiffMarkIcon (added/removed)</span>
          <div style={ROW}>
            <span style={SAMPLE}><DiffMarkIcon kind="added" /> added</span>
            <span style={SAMPLE}><DiffMarkIcon kind="removed" /> removed</span>
          </div>
        </div>
      </div>
    </div>
  );
}
