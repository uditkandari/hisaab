import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import initWasm from "ledger-wasm";
import App from "./App";
import "./styles.css";

async function bootstrap() {
  await initWasm();
  const rootEl = document.getElementById("root");
  if (!rootEl) {
    throw new Error("Missing #root element");
  }
  createRoot(rootEl).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
}

void bootstrap();
