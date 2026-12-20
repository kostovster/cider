import { SettingsGroup } from "@/components/blocks/settings-group";
import { DiagnosticsGroup } from "@/routes/admin/settings/groups/DiagnosticsGroup";
import { LocalNetworkGroup } from "@/routes/admin/settings/groups/LocalNetworkGroup";

/** Settings › Network: the local-network switch with the connections that use it, then Advanced. */
export function NetworkSecurity() {
  return (
    <div className="flex flex-col gap-6 lg:gap-8">
      <SettingsGroup anchor="local-network" label="Local network">
        <LocalNetworkGroup />
      </SettingsGroup>
      <SettingsGroup anchor="diagnostics" title="Advanced" drawn>
        <DiagnosticsGroup />
      </SettingsGroup>
    </div>
  );
}
