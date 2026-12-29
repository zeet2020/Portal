import { createTheme } from "@mui/material/styles";

// Dark theme carrying over the palette the hand-written stylesheet used, so
// the switch to MUI doesn't change how the app reads. The background here
// must stay in step with background_color in src-tauri/src/main.rs, or the window flashes
// a different colour before the webview paints.
export const theme = createTheme({
    palette: {
        mode: "dark",
        background: { default: "#0b0e17", paper: "#141926" },
        primary: { main: "#4f8cff", dark: "#3a72e0" },
        error: { main: "#ff5d6c" },
        success: { main: "#35c68a" },
        warning: { main: "#f4b942" },
        divider: "#263149",
        text: { primary: "#e6ebf5", secondary: "#93a0bd" },
    },
    shape: { borderRadius: 12 },
    typography: {
        fontFamily: '"Inter", system-ui, -apple-system, "Segoe UI", Roboto, sans-serif',
        fontSize: 15,
        button: { textTransform: "none", fontWeight: 600 },
    },
    components: {
        MuiPaper: {
            styleOverrides: {
                root: { backgroundImage: "none", border: "1px solid #263149" },
            },
        },
    },
});
