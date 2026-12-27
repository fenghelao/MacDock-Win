import { invoke, SeelenCommand } from "@seelen-ui/lib";
import { Icon } from "libs/ui/react/components/Icon/index.tsx";
import { Button, Switch, Tooltip } from "antd";
import { useTranslation } from "react-i18next";

import { EnvConfig } from "../shared/config/infra.ts";
import { DesktopDiagnostics } from "./DesktopDiagnostics.tsx";
import cs from "./infra.module.css";

import { getDrpc, getStreamingMode, setDrpc, setStreamingMode } from "./application.ts";

import { SettingsGroup, SettingsOption, SettingsSubGroup } from "../../components/SettingsBox/index.tsx";

const [isDevMode, isMsixBuild, isFixed] = await Promise.all([
  invoke(SeelenCommand.IsDevMode),
  invoke(SeelenCommand.IsAppxPackage),
  invoke(SeelenCommand.HasFixedRuntime),
]);

export function Information() {
  const drpc = getDrpc();
  const streamingMode = getStreamingMode();

  const { t } = useTranslation();

  function onToggleDrpc(value: boolean) {
    setDrpc(value);
  }

  function onToggleStreamingMode(value: boolean) {
    setStreamingMode(value);
  }

  return (
    <div className={cs.info}>
      <SettingsGroup>
        <SettingsSubGroup label="MacDock-Win">
          <SettingsOption
            label={t("extras.version")}
            description={isFixed ? t("extras.version_fixed") : false}
            action={
              <span className={cs.version}>
                v{EnvConfig.version} {isDevMode && "(dev)"} {isMsixBuild && "(msix)"} {isFixed && "(fixed)"}
              </span>
            }
          />
        </SettingsSubGroup>
      </SettingsGroup>

      <DesktopDiagnostics />

      <SettingsGroup>
        <SettingsOption
          label={t("extras.discord_rpc")}
          description={t("extras.discord_rpc_description")}
          action={<Switch value={drpc} onChange={onToggleDrpc} />}
        />

        <SettingsOption
          label={t("extras.streaming_mode")}
          description={t("extras.streaming_mode_description")}
          action={<Switch value={streamingMode} onChange={onToggleStreamingMode} />}
        />
      </SettingsGroup>

      <SettingsGroup>
        <SettingsOption>
          <b style={{ display: "flex", alignItems: "center", gap: "4px" }}>
            {t("extras.clear_icons")}
            <Tooltip title={t("extras.clear_icons_tooltip")}>
              <Icon iconName="LuCircleHelp" />
            </Tooltip>
          </b>
          <Button
            type="dashed"
            danger
            onClick={() => invoke(SeelenCommand.StateDeleteCachedIcons)}
            style={{ width: "50px" }}
          >
            <Icon iconName="IoReload" size={12} />
          </Button>
        </SettingsOption>
      </SettingsGroup>

      <SettingsGroup>
        <SettingsOption>
          <b>{t("extras.relaunch")}</b>
          <Button type="dashed" onClick={() => invoke(SeelenCommand.AppRestart)} style={{ width: "50px" }}>
            <Icon iconName="IoReload" size={12} />
          </Button>
        </SettingsOption>
        <SettingsOption>
          <b>{t("extras.exit")}</b>
          <Button type="dashed" danger onClick={() => invoke(SeelenCommand.AppExit)} style={{ width: "50px" }}>
            <Icon iconName="IoClose" />
          </Button>
        </SettingsOption>
      </SettingsGroup>
    </div>
  );
}
