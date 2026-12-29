import { useState } from "react";
import {
    Alert,
    Box,
    Button,
    Dialog,
    DialogActions,
    DialogContent,
    DialogContentText,
    DialogTitle,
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
    warning,
}: {
    checked: boolean;
    disabled?: boolean;
    onChange: (v: boolean) => void;
    label: string;
    hint: string;
    warning?: string | false | null;
}) {
    return (
        <>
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
            {warning && (
                <Alert severity="warning" variant="outlined" sx={{ mt: 1, ml: 7 }}>
                    {warning}
                </Alert>
            )}
        </>
    );
}

/** Asks for a new PIN twice: a typo would lock out every other machine. */
function PinDialog({
    changing,
    onCancel,
    onSave,
}: {
    changing: boolean;
    onCancel: () => void;
    onSave: (pin: string) => void;
}) {
    const [pin, setPin] = useState("");
    const [again, setAgain] = useState("");
    // Not while the second one is still on its way to being the same.
    const differs = !pin.startsWith(again);
    const field = { fullWidth: true, size: "small", type: "password" } as const;
    return (
        <Dialog open onClose={onCancel} fullWidth maxWidth="xs">
            <form
                onSubmit={(e) => {
                    e.preventDefault();
                    if (pin && pin === again) onSave(pin);
                }}
            >
                <DialogTitle>{changing ? "Change the PIN" : "Set a PIN"}</DialogTitle>
                <DialogContent>
                    <DialogContentText variant="body2" sx={{ mb: 2 }}>
                        Other machines need it to connect to this one. Use at least 6 letters or
                        digits, and not something others would think of.
                    </DialogContentText>
                    <TextField
                        {...field}
                        autoFocus
                        label="New PIN"
                        value={pin}
                        onChange={(e) => setPin(e.target.value)}
                        slotProps={{ htmlInput: { autoComplete: "new-password" } }}
                    />
                    <TextField
                        {...field}
                        sx={{ mt: 2 }}
                        label="Repeat the PIN"
                        value={again}
                        error={differs}
                        helperText={differs ? "The two are not the same." : " "}
                        onChange={(e) => setAgain(e.target.value)}
                        slotProps={{ htmlInput: { autoComplete: "new-password" } }}
                    />
                </DialogContent>
                <DialogActions>
                    <Button color="inherit" onClick={onCancel}>
                        Cancel
                    </Button>
                    <Button type="submit" variant="contained" disabled={!pin || pin !== again}>
                        {changing ? "Change PIN" : "Turn on"}
                    </Button>
                </DialogActions>
            </form>
        </Dialog>
    );
}

/** Only there does the lock screen need help as well. */
const WINDOWS = navigator.userAgent.includes("Windows");

export function SettingsPage({ section, settings, settingsError, onChange, onToast }: Props) {
    const [askingPin, setAskingPin] = useState(false);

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

    /** Shown at both switches, as either one can cause it. */
    const noTakeOver =
        settings.lockScreen &&
        !settings.startOnBoot &&
        "“Start Portal on login” is off: once someone has signed in here, other machines can't connect until Portal is opened.";

    async function setLockScreen(on: boolean) {
        await Backend.SetLockScreen(on);
        // The service steps aside at sign-in. Without Portal there to take
        // over, whoever signed in from afar couldn't get back in.
        if (on && !settings.startOnBoot) {
            await apply("startOnBoot", true, () => Backend.SetStartOnBoot(true), "start-on-login");
        }
    }

    async function savePin(pin: string) {
        try {
            await Backend.SetPIN(pin);
            await Backend.SetPINEnabled(true);
            setAskingPin(false);
            onChange({ pinEnabled: true });
        } catch (err) {
            onToast(`Could not save PIN: ${err}`);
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
                                ? "Copy text, files or folders on one machine and paste on the other. Files are fetched as you paste, so both machines have to be on."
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
                        checked={settings.pinEnabled}
                        onChange={(on) =>
                            on
                                ? setAskingPin(true)
                                : apply("pinEnabled", false, () => Backend.SetPIN(""), "PIN protection")
                        }
                        label="Require a PIN to connect to this machine"
                        hint={
                            settings.pinEnabled
                                ? "Machines connecting here, to control it or send it files, are asked for this PIN. They don't need it set themselves."
                                : "Off — machines connecting here aren't asked for anything."
                        }
                        warning={
                            !settings.pinEnabled &&
                            "Anything that can reach this machine can control it and send it files."
                        }
                    />

                    {settings.pinEnabled && (
                        <Button
                            size="small"
                            variant="outlined"
                            sx={{ mt: 1, ml: 7 }}
                            onClick={() => setAskingPin(true)}
                        >
                            Change PIN
                        </Button>
                    )}
                    {askingPin && (
                        <PinDialog
                            changing={settings.pinEnabled}
                            onCancel={() => setAskingPin(false)}
                            onSave={savePin}
                        />
                    )}

                    {settings.lockScreen !== null && (
                        <ToggleRow
                            checked={settings.lockScreen}
                            disabled={!settings.pinEnabled && !settings.lockScreen}
                            onChange={(v) =>
                                apply("lockScreen", v, () => setLockScreen(v), "control before sign-in")
                            }
                            label={
                                WINDOWS
                                    ? "Allow control of sign-in, lock screen and permission prompts"
                                    : "Allow control before anyone signs in"
                            }
                            hint={
                                !settings.pinEnabled
                                    ? "Needs a PIN. Set one above first."
                                    : settings.lockScreen
                                      ? WINDOWS
                                          ? "Machines with the PIN can control this one from startup, unlock it, and answer when Windows asks permission to make changes."
                                          : "Machines with the PIN can control this one from startup, and sign in on it."
                                      : WINDOWS
                                        ? "Off — those screens only take input from this computer's own keyboard and mouse. Turning this on installs a Windows service, and starts Portal on login."
                                        : "Off — after a restart, this machine is out of reach until someone signs in. Turning this on adds a system service, and starts Portal on login."
                            }
                            warning={noTakeOver}
                        />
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
                    warning={noTakeOver}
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
