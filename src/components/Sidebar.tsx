import { Box, Stack, Tooltip, Typography } from "@mui/material";
import DevicesIcon from "@mui/icons-material/Devices";
import LanIcon from "@mui/icons-material/Lan";
import PowerSettingsNewIcon from "@mui/icons-material/PowerSettingsNew";
import SendIcon from "@mui/icons-material/Send";
import SettingsIcon from "@mui/icons-material/Settings";

import type { Nav, View } from "../lib/nav";

const RAIL_WIDTH = 60;
const COLUMN_WIDTH = 200;

function RailButton({
    icon,
    label,
    active,
    danger,
    onClick,
}: {
    icon: React.ReactNode;
    label: string;
    active: boolean;
    /** Renders in the error colour on hover — for the one button that ends things. */
    danger?: boolean;
    onClick: () => void;
}) {
    return (
        <Tooltip title={label} placement="right" arrow>
            <Box
                component="button"
                onClick={onClick}
                aria-label={label}
                aria-current={active || undefined}
                sx={{
                    width: 40,
                    height: 40,
                    borderRadius: 2.5,
                    border: "none",
                    cursor: "pointer",
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "center",
                    bgcolor: active ? "action.selected" : "transparent",
                    color: active ? "primary.main" : "text.secondary",
                    transition: "background-color .15s, color .15s",
                    "&:hover": danger
                        ? { bgcolor: "action.hover", color: "error.main" }
                        : { bgcolor: "action.hover", color: "text.primary" },
                }}
            >
                {icon}
            </Box>
        </Tooltip>
    );
}

function NavRow({
    label,
    active,
    onClick,
    trailing,
}: {
    label: string;
    active: boolean;
    onClick: () => void;
    trailing?: React.ReactNode;
}) {
    return (
        <Box
            onClick={onClick}
            sx={{
                display: "flex",
                alignItems: "center",
                gap: 1,
                px: 1.25,
                py: 0.75,
                borderRadius: 1.5,
                cursor: "pointer",
                userSelect: "none",
                minWidth: 0,
                bgcolor: active ? "action.selected" : "transparent",
                "&:hover": { bgcolor: active ? "action.selected" : "action.hover" },
            }}
        >
            <Typography
                variant="body2"
                sx={{
                    flex: 1,
                    minWidth: 0,
                    fontWeight: active ? 600 : 400,
                    color: active ? "text.primary" : "text.secondary",
                    overflow: "hidden",
                    textOverflow: "ellipsis",
                    whiteSpace: "nowrap",
                }}
            >
                {label}
            </Typography>
            {trailing}
        </Box>
    );
}

function Count({ value }: { value: number }) {
    return (
        <Typography variant="caption" color="text.secondary">
            {value}
        </Typography>
    );
}

type Props = {
    nav: Nav;
    setNav: (n: Nav) => void;
    savedCount: number;
    onExit: () => void;
};

/**
 * Two-level sidebar: a narrow icon rail switches the top-level section, and
 * a second column lists that section's items. The rail keeps "which area am
 * I in" separate from "what's in it", so a growing machine list never
 * crowds the primary navigation. Sections with no items (Connect by
 * address) skip the second column entirely.
 */
export function Sidebar({ nav, setNav, savedCount, onExit }: Props) {
    const sections: { view: View; label: string; icon: React.ReactNode }[] = [
        { view: "machines", label: "Machines", icon: <DevicesIcon fontSize="small" /> },
        { view: "manual", label: "Connect by address", icon: <LanIcon fontSize="small" /> },
        { view: "files", label: "File drop", icon: <SendIcon fontSize="small" /> },
        { view: "settings", label: "Settings", icon: <SettingsIcon fontSize="small" /> },
    ];

    // Machines is the live scan and File drop is a single flow; neither has
    // anything to sub-divide, so both skip the second column entirely.
    const hasColumn = nav.view === "manual" || nav.view === "settings";

    return (
        <Box sx={{ display: "flex", flexShrink: 0, height: "100vh", position: "sticky", top: 0 }}>
            <Stack
                spacing={0.75}
                sx={{
                    width: RAIL_WIDTH,
                    flexShrink: 0,
                    alignItems: "center",
                    py: 1.5,
                    px: 0.75,
                    borderRight: "1px solid",
                    borderColor: "divider",
                    bgcolor: "background.paper",
                }}
            >
                <Tooltip title="Portal" placement="right" arrow>
                    {/* The real app icon rather than a text badge, so the rail
                        matches the window, taskbar and tray. Served at 256px
                        and drawn at 32 so it stays sharp on HiDPI. */}
                    <Box
                        component="img"
                        src="/appicon.png"
                        alt="Portal"
                        sx={{ width: 32, height: 32, borderRadius: 2, mb: 1, display: "block" }}
                    />
                </Tooltip>

                {sections.map((s) => (
                    <RailButton
                        key={s.view}
                        icon={s.icon}
                        label={s.label}
                        active={nav.view === s.view}
                        onClick={() => setNav({ view: s.view })}
                    />
                ))}

                {/* Pinned to the bottom. Closing the window only hides Portal
                    to the tray, and with the tray switched off there was no
                    way to actually shut it down. */}
                <Box sx={{ flexGrow: 1 }} />
                <RailButton
                    icon={<PowerSettingsNewIcon fontSize="small" />}
                    label="Exit Portal"
                    active={false}
                    danger
                    onClick={onExit}
                />
            </Stack>

            {hasColumn && (
                <Stack
                    spacing={0.5}
                    sx={{
                        width: COLUMN_WIDTH,
                        flexShrink: 0,
                        p: 1.5,
                        borderRight: "1px solid",
                        borderColor: "divider",
                        bgcolor: "background.paper",
                    }}
                >
                    {nav.view === "manual" && (
                        <>
                            <NavRow
                                label="Connect"
                                active={(nav.manual ?? "connect") === "connect"}
                                onClick={() => setNav({ view: "manual", manual: "connect" })}
                            />
                            <NavRow
                                label="Saved"
                                active={nav.manual === "saved"}
                                onClick={() => setNav({ view: "manual", manual: "saved" })}
                                trailing={<Count value={savedCount} />}
                            />
                        </>
                    )}

                    {nav.view === "settings" && (
                        <>
                            <NavRow
                                label="General"
                                active={(nav.settings ?? "general") === "general"}
                                onClick={() => setNav({ view: "settings", settings: "general" })}
                            />
                            <NavRow
                                label="Transfers"
                                active={nav.settings === "transfers"}
                                onClick={() => setNav({ view: "settings", settings: "transfers" })}
                            />
                            <NavRow
                                label="Security"
                                active={nav.settings === "security"}
                                onClick={() => setNav({ view: "settings", settings: "security" })}
                            />
                            <NavRow
                                label="Logs"
                                active={nav.settings === "logs"}
                                onClick={() => setNav({ view: "settings", settings: "logs" })}
                            />
                            <NavRow
                                label="About"
                                active={nav.settings === "about"}
                                onClick={() => setNav({ view: "settings", settings: "about" })}
                            />
                        </>
                    )}
                </Stack>
            )}
        </Box>
    );
}
