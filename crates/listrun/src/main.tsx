import { getCurrentWindow } from "@tauri-apps/api/window";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { WindowRoot } from "./WindowRoot";
import "./styles/global.css";

const root = document.getElementById("root");
if (!root) {
  throw new Error("找不到 #root 挂载点");
}

function windowLabel(): string {
  try {
    return getCurrentWindow().label;
  } catch {
    return "search";
  }
}

createRoot(root).render(
  <StrictMode>
    <WindowRoot label={windowLabel()} />
  </StrictMode>,
);
