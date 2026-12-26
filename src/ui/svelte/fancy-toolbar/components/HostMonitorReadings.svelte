<script lang="ts">
  import { t } from "../i18n/index.ts";
  import { systemState } from "../state/system.svelte.ts";

  const temperature = $derived(systemState.caseFanStatus?.temperatureC);
  const fanDuty = $derived(systemState.caseFanStatus?.dutyPercent);
  const temperatureFormat = $derived($t("host_monitor.temperature"));
  const fanDutyFormat = $derived($t("host_monitor.fan_duty"));
</script>

{#if temperature != null}
  <div class="ft-bar-item">
    <div class="ft-bar-item-content">
      <span>{temperatureFormat.replace("{{value}}", temperature.toFixed(0))}</span>
    </div>
  </div>
{/if}
{#if fanDuty != null}
  <div class="ft-bar-item">
    <div class="ft-bar-item-content">
      <span>{fanDutyFormat.replace("{{value}}", fanDuty.toFixed(0))}</span>
    </div>
  </div>
{/if}
