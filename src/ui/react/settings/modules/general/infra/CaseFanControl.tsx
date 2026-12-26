import { type AllSeelenCommandReturns, invoke, SeelenCommand } from "@seelen-ui/lib";
import { Switch } from "antd";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { SettingsGroup, SettingsOption, SettingsSubGroup } from "../../../components/SettingsBox/index.tsx";

const STATUS_REFRESH_MS = 2_000;

type FanStatus = AllSeelenCommandReturns[SeelenCommand.GetCaseFanStatus];
type ReadingFormat = "temperature_value" | "rpm_value" | "duty_value";

function errorDetails(error: unknown) {
  return error instanceof Error ? error.message : typeof error === "string" ? error : "";
}

export function CaseFanControl() {
  const { t, i18n } = useTranslation();
  const [status, setStatus] = useState<FanStatus>();
  const [changing, setChanging] = useState(false);
  const [readError, setReadError] = useState<string | null>(null);
  const [changeError, setChangeError] = useState<string | null>(null);

  useEffect(() => {
    if (changing) return;

    let active = true;
    let timer: number | undefined;

    async function refreshStatus() {
      try {
        const nextStatus = await invoke(SeelenCommand.GetCaseFanStatus);
        if (active) {
          setStatus(nextStatus);
          setReadError(null);
        }
      } catch (error) {
        if (active) setReadError(errorDetails(error));
      } finally {
        if (active) timer = window.setTimeout(refreshStatus, STATUS_REFRESH_MS);
      }
    }

    void refreshStatus();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [changing]);

  async function setEnabled(enabled: boolean) {
    setChanging(true);
    setChangeError(null);
    try {
      setStatus(await invoke(SeelenCommand.SetCaseFanEnabled, { enabled }));
    } catch (error) {
      setChangeError(errorDetails(error));
    } finally {
      setChanging(false);
    }
  }

  const numberFormat = new Intl.NumberFormat(i18n.resolvedLanguage, { maximumFractionDigits: 1 });
  function formatReading(value: number | null | undefined, format: ReadingFormat) {
    return readError !== null || value == null
      ? t("general.case_fan.no_reading")
      : t(`general.case_fan.${format}`, { value: numberFormat.format(value) });
  }

  let statusLabel = t("general.case_fan.loading");
  if (readError !== null || status?.available === false) {
    statusLabel = t("general.case_fan.unavailable");
  } else if (status) {
    const statusKey = status.running ? "running" : status.enabled ? "waiting" : "off";
    statusLabel = t(`general.case_fan.${statusKey}`);
  }

  return (
    <SettingsGroup>
      <SettingsSubGroup label={t("general.case_fan.title")}>
        <SettingsOption
          label={t("general.case_fan.automatic")}
          description={t("general.case_fan.description")}
          action={
            <Switch
              aria-label={t("general.case_fan.automatic")}
              checked={status?.enabled ?? false}
              disabled={!status || (!status.available && !status.enabled) || readError !== null}
              loading={changing || (!status && readError === null)}
              onChange={setEnabled}
            />
          }
        />
        <SettingsOption label={t("general.case_fan.status")} action={<span role="status">{statusLabel}</span>} />
        <SettingsOption
          label={t("general.case_fan.temperature")}
          action={formatReading(status?.temperatureC, "temperature_value")}
        />
        <SettingsOption label={t("general.case_fan.speed")} action={formatReading(status?.rpm, "rpm_value")} />
        <SettingsOption
          label={t("general.case_fan.duty")}
          action={formatReading(status?.dutyPercent, "duty_value")}
        />
        {changeError !== null && <div role="alert">{t("general.case_fan.change_error", { details: changeError })}</div>}
        {readError !== null && <div role="alert">{t("general.case_fan.read_error", { details: readError })}</div>}
        {status?.error && <div role="alert">{status.error}</div>}
      </SettingsSubGroup>
    </SettingsGroup>
  );
}
