import { useState } from "react";
import {
    Box,
    Button,
    Divider,
    FormControlLabel,
    MenuItem,
    Paper,
    Stack,
    Switch,
    TextField,
    Typography,
} from "@mui/material";

import { Backend } from "../lib/backend";
import type { Settings } from "../types";
import type { SettingsSection } from "../lib/nav";

type Props = {
    section: SettingsSection;
    settings: Settings;
    settingsError: string;
    onChange: (patch: Partial<Settings>) => void;
    onToast: (msg: string) => void;
};

/** One labelled switch row, since this page is mostly rows of them. */
function ToggleRow({
    checked,
    disabled,
    onChange,
    label,
    hint,
}: {
    checked: boolean;
    disabled?: boolean;
    onChange: (v: boolean) => void;
    label: string;
    hint: string;
}) {
    return (
        <FormControlLabel
            sx={{ display: "flex", ml: 0, mt: 1 }}
            control={
                <Switch checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} />
            }
            labelPlacement="end"
            label={
                <Box sx={{ ml: 1 }}>
                    <Typography variant="body2">{label}</Typography>
                    <Typography variant="caption" color="text.secondary">
                        {hint}
                    </Typography>
                </Box>
            }
        />
    );
}

export function SettingsPage({ section, settings, settingsError, onChange, onToast }: Props) {
    const [pin, setPin] = useState(settings.pin);
    const [pinSaved, setPinSaved] = useState(settings.pin);
    // Switched on but no PIN saved yet: the field is showing, protection
    // isn't — the backend won't enforce an empty PIN. Saving one finishes it.
    const [pinPending, setPinPending] = useState(false);
    const pinOn = settings.pinEnabled || pinPending;

    // Each toggle mirrors real OS or daemon state, so a failed write reverts
    // rather than leaving the UI claiming a change that didn't happen.
    async function apply<K extends keyof Settings>(
        key: K,
        value: Settings[K],
        call: () => Promise<unknown>,
        what: string,
    ) {
        const previous = settings[key];
        onChange({ [key]: value } as Partial<Settings>);
        try {
            await call();
        } catch (err) {
            onChange({ [key]: previous } as Partial<Settings>);
            onToast(`Could not change ${what}: ${err}`);
        }
    }

    async function savePin() {
        try {
            await Backend.SetPIN(pin);
            setPinSaved(pin);
            if (!pin) {
                // The backend turns protection off with the PIN; mirror it.
                setPinPending(false);
                onChange({ pin, pinEnabled: false });
                onToast("PIN cleared — protection is off.");
                return;
            }
            if (pinPending) {
                await Backend.SetPINEnabled(true);
                setPinPending(false);
                onChange({ pin, pinEnabled: true });
            } else {
                onChange({ pin });
            }
            onToast("PIN saved. Other machines will be asked for it when they connect.");
        } catch (err) {
            onToast(`Could not save PIN: ${err}`);
        }
    }

    function togglePin(on: boolean) {
        if (!on) {
            setPinPending(false);
            if (settings.pinEnabled) {
                apply("pinEnabled", false, () => Backend.SetPINEnabled(false), "PIN protection");
            }
            return;
        }
        if (pinSaved) {
            apply("pinEnabled", true, () => Backend.SetPINEnabled(true), "PIN protection");
        } else {
            setPinPending(true);
        }
    }

    async function chooseFolder() {
        try {
            const dir = await Backend.ChooseDownloadDir();
            if (dir) onChange({ downloadDir: dir });
        } catch (err) {
            onToast(`Could not change the folder: ${err}`);
        }
    }

    if (section === "transfers") {
        return (
            <Stack spacing={2.5}>
                <Paper sx={{ p: 2 }}>
                    <Typography variant="overline" color="text.secondary">
                        Transfers
                    </Typography>

                    <ToggleRow
                        checked={settings.clipboardSync}
                        onChange={(v) =>
                            apply("clipboardSync", v, () => Backend.SetClipboardSync(v), "clipboard sharing")
                        }
                        label="Share the clipboard during a session"
                        hint={
                            settings.clipboardSync
                                ? "Copy on either machine, paste on the other. Only while a session is active."
                                : "Each machine keeps its own clipboard."
                        }
                    />

                    <ToggleRow
                        checked={settings.autoAcceptFiles}
                        onChange={(v) =>
                            apply("autoAcceptFiles", v, () => Backend.SetAutoAcceptFiles(v), "auto-accept")
                        }
                        label="Accept incoming files automatically"
                        hint={
                            settings.autoAcceptFiles
                                ? "Files sent to this machine are saved without asking."
                                : "Every incoming file waits for you to accept it here, and is refused if nobody answers within a minute."
                        }
                    />

                    <Divider sx={{ my: 2 }} />

                    <Typography variant="body2">Save received files to</Typography>
                    <Stack direction="row" spacing={1} sx={{ alignItems: "center", mt: 1 }}>
                        <TextField
                            size="small"
                            fullWidth
                            value={settings.downloadDir}
                            slotProps={{ input: { readOnly: true } }}
                        />
                        <Button variant="outlined" onClick={chooseFolder} sx={{ flexShrink: 0 }}>
                            Change…
                        </Button>
                    </Stack>
                    <Typography variant="caption" color="text.secondary" sx={{ display: "block", mt: 1 }}>
                        A file that would overwrite one already there is saved alongside it instead.
                    </Typography>
                </Paper>
            </Stack>
        );
    }

    if (section === "security") {
        return (
            <Stack spacing={2.5}>
                <Paper sx={{ p: 2 }}>
                    <Typography variant="overline" color="text.secondary">
                        Security
                    </Typography>

                    <ToggleRow
                        checked={pinOn}
                        onChange={togglePin}
                        label="Require a PIN to connect to this machine"
                        hint={
                            pinPending
                                ? "Enter a PIN and save it to turn this on."
                                : settings.pinEnabled
                                  ? "Machines connecting here, to control it or send it files, are asked for this PIN. They don't need it set themselves."
                                  : "Off — anything on this network can control this machine."
                        }
                    />

                    {pinOn && (
                        <Stack direction="row" spacing={1} sx={{ alignItems: "center", mt: 1.5 }}>
                            <TextField
                                size="small"
                                type="password"
                                fullWidth
                                placeholder="no PIN set"
                                value={pin}
                                onChange={(e) => setPin(e.target.value)}
                                onKeyDown={(e) => {
                                    if (e.key === "Enter") savePin();
                                }}
                                slotProps={{ htmlInput: { autoComplete: "off" } }}
                            />
                            <Button variant="outlined" disabled={pin === pinSaved} onClick={savePin}>
                                Save
                            </Button>
                        </Stack>
                    )}

                    {!settings.pinEnabled && (
                        <Typography variant="caption" color="warning.main" sx={{ display: "block", mt: 1 }}>
                            Anything that can reach this machine can control it and send it files.
                        </Typography>
                    )}

                    <Divider sx={{ my: 2 }} />
                    <Typography variant="caption" color="text.secondary">
                        Traffic is always encrypted (TLS 1.3). Machines you have connected to before
                        are remembered by key, so an impersonator is refused automatically.
                    </Typography>
                </Paper>
            </Stack>
        );
    }

    return (
        <Stack spacing={2.5}>
            <Paper sx={{ p: 2 }}>
                <Typography variant="overline" color="text.secondary">
                    General
                </Typography>

                <ToggleRow
                    checked={settings.startOnBoot}
                    disabled={!!settingsError}
                    onChange={(v) =>
                        apply("startOnBoot", v, () => Backend.SetStartOnBoot(v), "start-on-login")
                    }
                    label="Start Portal on login"
                    hint={
                        settingsError
                            ? `Unavailable: ${settingsError}`
                            : "Starts minimised to the tray when you sign in."
                    }
                />

                <ToggleRow
                    checked={settings.trayEnabled}
                    onChange={(v) =>
                        apply("trayEnabled", v, () => Backend.SetTrayEnabled(v), "the tray icon")
                    }
                    label="Show tray icon"
                    hint={
                        settings.trayEnabled
                            ? "Status and a quick Disconnect from the system tray."
                            : "Hidden — the app is only reachable through this window."
                    }
                />

                <ToggleRow
                    checked={settings.keepAwake}
                    onChange={(v) =>
                        apply("keepAwake", v, () => Backend.SetKeepAwake(v), "keep awake")
                    }
                    label="Keep this machine awake during a session"
                    hint={
                        settings.keepAwake
                            ? "Stops sleep, screen blanking and locking while a session is active."
                            : "This machine may lock or sleep mid-session — while controlling another machine its keyboard is captured, so the desktop sees no activity."
                    }
                />

                <ToggleRow
                    checked={settings.discoveryEnabled}
                    onChange={(v) =>
                        apply("discoveryEnabled", v, () => Backend.SetDiscoveryEnabled(v), "discovery")
                    }
                    label="Discoverable on the network"
                    hint={
                        settings.discoveryEnabled
                            ? "Announces this machine and lists others nearby."
                            : "Hidden — connect by typing an address instead."
                    }
                />

                <ToggleRow
                    checked={settings.checkUpdates}
                    onChange={(v) =>
                        apply("checkUpdates", v, () => Backend.SetCheckUpdates(v), "update checks")
                    }
                    label="Check for new versions"
                    hint={
                        settings.checkUpdates
                            ? "Asks GitHub once a day whether a newer release exists. Nothing about this machine is sent."
                            : "Off — Portal makes no requests outside your network."
                    }
                />

                <Divider sx={{ my: 2 }} />

                <TextField
                    select
                    size="small"
                    fullWidth
                    label="Connection protocol"
                    value={settings.transport}
                    onChange={(e) => {
                        const v = e.target.value as Settings["transport"];
                        apply("transport", v, () => Backend.SetTransport(v), "the connection protocol");
                    }}
                    helperText={
                        settings.transport === "quic"
                            ? "Can stay smoother on weak Wi-Fi. Needs UDP allowed, and a Portal with QUIC on the other machine."
                            : "Works with every version of Portal. The safe choice."
                    }
                >
                    <MenuItem value="websocket">WebSocket (TCP) — default</MenuItem>
                    <MenuItem value="quic">QUIC (UDP)</MenuItem>
                </TextField>
            </Paper>
        </Stack>
    );
}
