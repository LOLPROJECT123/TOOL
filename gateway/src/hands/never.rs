//! What TOOL never controls, told from the program file and the window class.
//! What cannot be told is refused too.

// The desktop gives the long, final path of the program file; this list reads
// its last part.

use super::types::{program_name, Level, Never, Ours, WindowRef};
use std::path::Path;

const TERMINALS: &[&str] = &[
    "windowsterminal", "wt", "openconsole", "conhost", "cmd", "powershell", "powershell_ise", "pwsh",
    "wsl", "wslhost", "ubuntu", "bash", "sh", "git-bash", "mintty", "putty", "kitty", "alacritty",
    "wezterm", "wezterm-gui", "conemu", "tabby", "hyper", "securecrt", "mobaxterm", "ssh",
];

/// Editors with a terminal of their own or a way to run commands.
const EDITORS: &[&str] = &[
    "code", "code - insiders", "codium", "vscodium", "cursor", "windsurf", "devenv", "idea", "pycharm",
    "webstorm", "clion", "rider", "goland", "phpstorm", "rubymine", "rustrover", "datagrip", "studio",
    "eclipse", "zed", "sublime_text", "gvim", "vim", "nvim", "nvim-qt", "emacs", "notepad++", "rstudio",
];

/// The shell, launchers, file managers and other ways to start programs.
const STARTERS: &[&str] = &[
    "explorer", "searchhost", "searchapp", "startmenuexperiencehost", "shellexperiencehost", "taskmgr",
    "mmc", "regedit", "systemsettings", "control", "rundll32", "wscript", "cscript", "mshta", "msiexec",
    "hh", "openwith", "totalcmd", "doublecmd", "files", "everything", "powertoys.powerlauncher",
];

/// Holds the windows of other programs, Settings among them.
const HOSTS: &[&str] = &["applicationframehost"];

const PASSWORD_MANAGERS: &[&str] = &[
    "keepass", "keepassxc", "1password", "bitwarden", "lastpass", "dashlane", "nordpass", "protonpass",
    "enpass", "keeperpasswordmanager", "roboform",
];

const SIGN_IN: &[&str] = &[
    "credentialuibroker", "consent", "logonui", "lockapp", "securityhealthhost", "sechealthui", "credwiz",
];

const BROWSERS: &[&str] = &[
    "chrome", "msedge", "msedgewebview2", "firefox", "brave", "opera", "vivaldi", "iexplore", "arc",
    "chromium", "librewolf", "waterfox", "tor", "safari",
];

const OTHER_COMPUTERS: &[&str] = &[
    "mstsc", "msrdc", "vmconnect", "vmware", "vmware-view", "virtualboxvm", "anydesk", "teamviewer",
    "rustdesk", "vncviewer", "scrcpy", "phoneexperiencehost",
];

const SCREEN_CAPTURE: &[&str] = &["snippingtool", "screensketch", "obs"];

const ITSELF: &[&str] = &["harnessd"];

const TERMINAL_CLASSES: &[&str] = &[
    "consolewindowclass", "cascadia_hosting_window_class", "pseudoconsolewindow", "mintty", "putty",
    "virtualconsoleclass",
];

const SHELL_CLASSES: &[&str] = &["shell_traywnd", "shell_secondarytraywnd", "progman", "workerw"];

const SIGN_IN_CLASSES: &[&str] = &["credential dialog xaml host"];

/// A program name without a trailing "64" or "32".
fn bare(name: &str) -> &str {
    let short = name.strip_suffix("64").or_else(|| name.strip_suffix("32")).unwrap_or(name);
    short.trim_end_matches(['-', '_'])
}

/// The part of the list that goes by program file alone.
pub fn why_never_program(exe: &Path) -> Option<Never> {
    let name = program_name(exe);
    if name.is_empty() {
        return Some(Never::Unknown);
    }
    let lists: [(&[&str], Never); 10] = [
        (ITSELF, Never::Itself),
        (TERMINALS, Never::Terminal),
        (EDITORS, Never::Editor),
        (STARTERS, Never::StartsPrograms),
        (HOSTS, Never::HostedApp),
        (PASSWORD_MANAGERS, Never::PasswordManager),
        (SIGN_IN, Never::SignIn),
        (BROWSERS, Never::Browser),
        (OTHER_COMPUTERS, Never::OtherComputer),
        (SCREEN_CAPTURE, Never::ScreenCapture),
    ];
    let name = bare(&name);
    lists.iter().find(|(names, _)| names.iter().any(|n| bare(n) == name)).map(|(_, never)| *never)
}

pub fn why_never(window: &WindowRef) -> Option<Never> {
    if window.ours == Ours::Yes || window.app.pid == std::process::id() {
        return Some(Never::Itself);
    }
    if let Some(never) = why_never_program(&window.app.exe) {
        return Some(never);
    }
    let class = window.class.to_lowercase();
    if TERMINAL_CLASSES.contains(&class.as_str()) {
        return Some(Never::Terminal);
    }
    if SHELL_CLASSES.contains(&class.as_str()) {
        return Some(Never::StartsPrograms);
    }
    if SIGN_IN_CLASSES.contains(&class.as_str()) {
        return Some(Never::SignIn);
    }
    if window.ours == Ours::Unknown {
        return Some(Never::Unknown);
    }
    match window.level {
        Level::Ours => None,
        Level::Higher => Some(Never::Administrator),
        Level::Unknown => Some(Never::Unknown),
    }
}
