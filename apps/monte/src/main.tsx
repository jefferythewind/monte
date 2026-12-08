import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
// The LiveViewer's own font faces (Inter and Roboto Mono, embedded), so both
// UIs set type the same and neither asks a font server.
import "../../../crates/live_viewer/src/ui/fonts.css";
import "./ds/base.css";
import { App } from "./app/App.tsx";
import { adoptLegacyUrl } from "./app/legacyUrl.ts";

adoptLegacyUrl();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
