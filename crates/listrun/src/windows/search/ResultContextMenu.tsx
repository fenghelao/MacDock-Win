import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useI18n } from "../../app/stores/settingsStore";
import styles from "./ResultContextMenu.module.css";

export interface ContextTarget {
  path: string;
  name: string;
  x: number;
  y: number;
  open: () => void;
}

export function ResultContextMenu({
  target,
  onClose,
}: {
  target: ContextTarget;
  onClose: () => void;
}) {
  const t = useI18n();
  const menu = useRef<HTMLDivElement>(null);
  const [failed, setFailed] = useState(false);
  useLayoutEffect(() => {
    const element = menu.current;
    if (!element) return;
    const scale = Number(document.documentElement.style.getPropertyValue("--ui-scale")) || 1;
    element.style.maxHeight = `${(window.innerHeight - 8) / scale}px`;
    element.style.maxWidth = `${(window.innerWidth - 8) / scale}px`;
    element.style.left = `${
      Math.max(4, Math.min(target.x, window.innerWidth - element.offsetWidth * scale - 8)) / scale
    }px`;
    element.style.top = `${
      Math.max(4, Math.min(target.y, window.innerHeight - element.offsetHeight * scale - 8)) / scale
    }px`;
    element.querySelector<HTMLButtonElement>("button")?.focus();
  }, [target]);
  useEffect(() => {
    const close = (event: PointerEvent) => {
      if (!menu.current?.contains(event.target as Node)) onClose();
    };
    const closeOnScroll = () => onClose();
    document.addEventListener("pointerdown", close);
    window.addEventListener("resize", closeOnScroll);
    return () => {
      document.removeEventListener("pointerdown", close);
      window.removeEventListener("resize", closeOnScroll);
    };
  }, [onClose]);
  const run = (action: string) => {
    setFailed(false);
    void invoke(
      action === "system" ? "show_shell_context_menu" : "execute_path_action",
      action === "system" ? { path: target.path } : { path: target.path, action },
    )
      .then(onClose)
      .catch(() => setFailed(true));
  };
  return createPortal(
    <div
      className={styles.menu}
      ref={menu}
      role="menu"
      aria-label={t("menu.aria")}
      onContextMenu={(event) => event.preventDefault()}
      onKeyDown={(event) => {
        if (event.key === "Escape" || event.key === "ArrowLeft") {
          event.preventDefault();
          event.stopPropagation();
          onClose();
          return;
        }
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
        event.preventDefault();
        const items = Array.from(menu.current?.querySelectorAll<HTMLButtonElement>("button") ?? []);
        const current = items.indexOf(document.activeElement as HTMLButtonElement);
        items[
          (current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length
        ]?.focus();
      }}
    >
      <div className={styles.name} title={target.path}>
        {target.name}
      </div>
      <button
        role="menuitem"
        onClick={() => {
          target.open();
          onClose();
        }}
      >
        {t("menu.open")}
      </button>
      <button role="menuitem" onClick={() => run("open_containing_directory")}>
        {t("menu.openFolder")}
      </button>
      <button role="menuitem" onClick={() => run("reveal_in_explorer")}>
        {t("menu.reveal")}
      </button>
      <hr />
      <button role="menuitem" onClick={() => run("copy_path")}>
        {t("menu.copyPath")}
      </button>
      <button role="menuitem" onClick={() => run("copy_parent_path")}>
        {t("menu.copyFolderPath")}
      </button>
      <hr />
      <button role="menuitem" onClick={() => run("system")}>
        {t("menu.system")}
      </button>
      {failed && <small role="alert">{t("menu.failed")}</small>}
    </div>,
    document.body,
  );
}
