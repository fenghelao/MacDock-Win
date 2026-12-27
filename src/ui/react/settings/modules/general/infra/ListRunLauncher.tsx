import { type AllSeelenCommandReturns, invoke, SeelenCommand } from "@seelen-ui/lib";
import { Button, Space, Tag } from "antd";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SettingsGroup, SettingsOption, SettingsSubGroup } from "../../../components/SettingsBox/index.tsx";

const STATUS_REFRESH_MS = 3_000;

type ListRunStatus = AllSeelenCommandReturns[SeelenCommand.GetListRunStatus];

export function ListRunLauncher() {
  const { t } = useTranslation();
  const [status, setStatus] = useState<ListRunStatus>();
  const [actionError, setActionError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    let timer: number | undefined;

    async function refresh() {
      try {
        const next = await invoke(SeelenCommand.GetListRunStatus);
        if (active) setStatus(next);
      } catch {
        // Keep the last known status if the background IPC is temporarily busy.
      } finally {
        if (active) timer = window.setTimeout(refresh, STATUS_REFRESH_MS);
      }
    }

    void refresh();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, []);

  async function runAction(command: SeelenCommand.OpenListRun | SeelenCommand.OpenListRunSettings) {
    setActionError(null);
    try {
      await invoke(command);
    } catch (error) {
      setActionError(error instanceof Error ? error.message : typeof error === "string" ? error : "");
    }
  }

  let statusLabel = t("general.listrun.loading");
  if (status) {
    statusLabel = !status.available
      ? t("general.listrun.unavailable")
      : status.running
      ? t("general.listrun.running")
      : t("general.listrun.stopped");
  }

  return (
    <SettingsGroup>
      <SettingsSubGroup label={t("general.listrun.title")}>
        <SettingsOption
          label={t("general.listrun.actions")}
          description={t("general.listrun.description")}
          action={
            <Space size="small">
              <Button onClick={() => void runAction(SeelenCommand.OpenListRun)}>
                {t("general.listrun.open_search")}
              </Button>
              <Button type="primary" onClick={() => void runAction(SeelenCommand.OpenListRunSettings)}>
                {t("general.listrun.open_settings")}
              </Button>
            </Space>
          }
        />
        <SettingsOption label={t("general.listrun.status")} action={<span role="status">{statusLabel}</span>} />
        <SettingsOption
          label={t("general.listrun.search_hotkey")}
          action={<Tag>{status?.searchHotkey ?? "Alt+Space"}</Tag>}
        />
        <SettingsOption
          label={t("general.listrun.filter_hotkey")}
          action={<Tag>{status?.explorerFilterHotkey ?? "Ctrl+F"}</Tag>}
        />
        <SettingsOption
          label={t("general.listrun.quick_switch_hotkey")}
          action={
            <Space size="small">
              <Tag>{status?.quickSwitchHotkey ?? "Ctrl+G"}</Tag>
              {status?.doubleCtrl && <Tag>{t("general.listrun.double_ctrl")}</Tag>}
            </Space>
          }
        />
        <SettingsOption
          label={t("general.listrun.indexed_directories")}
          action={status ? String(status.indexedDirectories) : "—"}
        />
        {actionError !== null && <div role="alert">{t("general.listrun.action_error", { details: actionError })}</div>}
      </SettingsSubGroup>
    </SettingsGroup>
  );
}
