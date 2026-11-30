import { invoke, SeelenCommand } from "@seelen-ui/lib";
import { Button } from "antd";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { SettingsGroup, SettingsOption, SettingsSubGroup } from "../../components/SettingsBox/index.tsx";

const ISSUES_URL = "https://github.com/fenghelao/MacDock-Win/issues/new/choose";

export function DesktopDiagnostics() {
  const { t } = useTranslation();
  const [exporting, setExporting] = useState(false);
  const [reportPath, setReportPath] = useState<string>();
  const [error, setError] = useState<"export" | "open">();

  async function exportDiagnostics() {
    setExporting(true);
    setError(undefined);
    try {
      const path = await invoke(SeelenCommand.ExportDesktopDiagnostics);
      if (path) {
        setReportPath(path);
      }
    } catch (error) {
      console.error(error);
      setError("export");
    } finally {
      setExporting(false);
    }
  }

  async function open(path: string, reveal = false) {
    setError(undefined);
    try {
      if (reveal) {
        await invoke(SeelenCommand.SelectFileOnExplorer, { path });
      } else {
        await invoke(SeelenCommand.OpenFile, { path });
      }
    } catch (error) {
      console.error(error);
      setError("open");
    }
  }

  return (
    <SettingsGroup>
      <SettingsSubGroup label={t("extras.diagnostics.title")}>
        <SettingsOption
          label={t("extras.diagnostics.logs")}
          description={t("extras.diagnostics.description")}
          action={<Button loading={exporting} onClick={exportDiagnostics}>{t("extras.diagnostics.export")}</Button>}
        />
        {reportPath && (
          <SettingsOption
            label={<span role="status">{t("extras.diagnostics.saved")}</span>}
            action={
              <>
                <Button onClick={() => open(reportPath)}>{t("extras.diagnostics.review")}</Button>
                <Button onClick={() => open(reportPath, true)}>{t("extras.diagnostics.show_in_folder")}</Button>
              </>
            }
          />
        )}
        <SettingsOption
          label={t("extras.diagnostics.feedback")}
          description={t("extras.diagnostics.feedback_description")}
          action={<Button onClick={() => open(ISSUES_URL)}>{t("extras.diagnostics.report")}</Button>}
        />
        {error && (
          <div role="alert">
            {t(error === "export" ? "extras.diagnostics.export_failed" : "extras.diagnostics.open_failed")}
          </div>
        )}
      </SettingsSubGroup>
    </SettingsGroup>
  );
}
