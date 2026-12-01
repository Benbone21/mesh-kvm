//! Control administrator windows, on Windows. Windows won't let an ordinary program move the mouse
//! or type into a window that runs as administrator, such as G-Helper or RustDesk, so while one of
//! those is in front most of what the other device sends is thrown away.
//!
//! With this on, a scheduled task starts mesh-kvm with administrator rights at sign-in. The task
//! runs a copy in Program Files, where only an administrator can change it: a task that ran the
//! copy in the person's own folder would hand administrator rights to anything that replaced it.
//! Updates then swap that copy, from the service that already runs as administrator and checks
//! every release's signature. Turning it on or off asks once, through Windows' own prompt.
//!
//! The pure parts are here for every OS, so that they're tested everywhere.

#![cfg_attr(not(target_os = "windows"), allow(dead_code))]

/// The scheduled task that starts mesh-kvm at sign-in.
pub const TASK: &str = "mesh-kvm";
/// A task that runs once, without administrator rights, to start mesh-kvm again after it's off.
pub const START_TASK: &str = "mesh-kvm-start";
/// The login script beside the protected copy.
pub const LOGIN_SCRIPT: &str = "mesh-kvm-login.vbs";
/// What a failed turn on or off leaves for the app to show.
const NOTE_NAME: &str = "admin-note.txt";
/// The flag the elevated helper runs with.
pub const FLAG: &str = "--admin-windows";

/// What the elevated helper is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Copy this exe into Program Files, set up the task and start from it. Run again when it's
    /// already on, it brings the copy up to date with this exe.
    On,
    /// Take it all away and start the copy in the person's own folder.
    Off,
    /// Take it all away and start nothing: for the uninstaller.
    Remove,
}

impl Mode {
    pub fn parse(word: &str) -> Option<Mode> {
        match word {
            "on" => Some(Mode::On),
            "off" => Some(Mode::Off),
            "remove" => Some(Mode::Remove),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Mode::On => "on",
            Mode::Off => "off",
            Mode::Remove => "remove",
        }
    }
}

fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A task that runs `wscript.exe` on `script` as `user`. `highest` gives it administrator rights;
/// `at_sign_in` starts it when `user` signs in, otherwise it only runs when asked. It runs at
/// normal priority, on battery too, for as long as it likes: Task Scheduler's own defaults are a
/// low priority and a stop after three days.
pub fn task_xml(user: &str, wscript: &str, script: &str, highest: bool, at_sign_in: bool) -> String {
    let user = xml_text(user);
    let triggers = if at_sign_in {
        format!("<Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>")
    } else {
        "<Triggers/>".to_string()
    };
    let level = if highest { "HighestAvailable" } else { "LeastPrivilege" };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
         <Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
         <RegistrationInfo><Description>Starts mesh-kvm when you sign in, with administrator rights so that it can control \
         windows opened as administrator. Turn off Control administrator windows in mesh-kvm to remove it.</Description></RegistrationInfo>\
         {triggers}\
         <Principals><Principal id=\"Author\"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>{level}</RunLevel></Principal></Principals>\
         <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\
         <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
         <AllowHardTerminate>true</AllowHardTerminate><StartWhenAvailable>false</StartWhenAvailable>\
         <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\
         <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>\
         <AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><Hidden>false</Hidden>\
         <RunOnlyIfIdle>false</RunOnlyIfIdle><WakeToRun>false</WakeToRun>\
         <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>\
         <Actions Context=\"Author\"><Exec><Command>{}</Command><Arguments>\"{}\"</Arguments></Exec></Actions>\
         </Task>\r\n",
        xml_text(wscript),
        xml_text(script)
    )
}

/// UTF-16 with its byte order mark, which is what `schtasks /XML` reads.
pub fn utf16_file(text: &str) -> Vec<u8> {
    [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect()
}

/// What the app shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Status {
    /// The protected copy is installed, so the task starts it at sign-in.
    pub on: bool,
    /// This service runs with administrator rights.
    pub elevated: bool,
    /// Waiting for the administrator prompt, or for the change to finish.
    pub busy: bool,
    pub note: Option<String>,
}

/// Whether to do anything for a request to turn it `on` or off.
pub fn needs_change(on: bool, is_on: bool, elevated: bool) -> bool {
    if on {
        // On but not running as administrator: the task hasn't run since. Doing it again starts it.
        !is_on || !elevated
    } else {
        is_on
    }
}

/// The note for a helper that failed: what it left, or its exit code.
pub fn failure_note(left: Option<String>, declined: bool) -> String {
    if declined {
        return "The administrator prompt was turned down, so nothing changed.".to_string();
    }
    left.filter(|note| !note.trim().is_empty())
        .unwrap_or_else(|| "Couldn't change Control administrator windows. The reason may be in mesh-kvm's log.".to_string())
}

#[cfg(target_os = "windows")]
pub use imp::*;

#[cfg(not(target_os = "windows"))]
pub fn admin_exe() -> Option<std::path::PathBuf> {
    None
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use crate::app::install;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_ProgramFiles, SHGetKnownFolderPath, ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const ERROR_CANCELLED: u32 = 1223;
    /// How long a locked file or folder is tried again: a stopped exe takes a moment to let go.
    const LET_GO_WITHIN: Duration = Duration::from_secs(15);
    const TRY_AGAIN: Duration = Duration::from_millis(500);
    /// How long the sign-in task gets to start the service before it's started directly.
    const TASK_STARTS_WITHIN: Duration = Duration::from_secs(20);

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn from_pwstr(text: *const u16) -> String {
        let mut len = 0;
        // SAFETY: a NUL-terminated string from the system.
        unsafe {
            while *text.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        }
    }

    /// Program Files, from the registry through the shell rather than from `%ProgramFiles%`, which
    /// the person can set to a folder of their own.
    fn program_files() -> Option<PathBuf> {
        let mut path = std::ptr::null_mut();
        // SAFETY: an out-pointer the shell fills, freed below.
        let result = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, std::ptr::null_mut(), &mut path) };
        if result != 0 || path.is_null() {
            return None;
        }
        let text = from_pwstr(path);
        // SAFETY: memory the shell allocated, freed once.
        unsafe { CoTaskMemFree(path.cast()) };
        Some(PathBuf::from(text))
    }

    pub fn admin_folder() -> Option<PathBuf> {
        program_files().map(|dir| dir.join("mesh-kvm"))
    }

    /// The protected copy, if it's installed.
    pub fn admin_exe() -> Option<PathBuf> {
        admin_folder().map(|dir| dir.join("mesh-kvm.exe")).filter(|exe| exe.exists())
    }

    pub fn is_on() -> bool {
        admin_exe().is_some()
    }

    /// True when this process has administrator rights, which can't change while it runs.
    pub fn elevated() -> bool {
        static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ELEVATED.get_or_init(read_elevation)
    }

    fn read_elevation() -> bool {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: this process's own token, closed below.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut size = 0;
            let got = GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            );
            CloseHandle(token);
            got != 0 && elevation.TokenIsElevated != 0
        }
    }

    /// A tool in System32, by its full path, so that nothing on `PATH` stands in for it.
    fn system_tool(name: &str) -> PathBuf {
        let mut buffer = [0u16; 260];
        // SAFETY: the buffer and its length.
        let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        let dir = if len > 0 && len < buffer.len() { String::from_utf16_lossy(&buffer[..len]) } else { r"C:\Windows\System32".to_string() };
        PathBuf::from(dir).join(name)
    }

    fn run(tool: &str, args: &[&str]) -> Result<(), String> {
        let output = Command::new(system_tool(tool))
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Couldn't run {tool}: {e}"))?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let said = if said.is_empty() { String::from_utf8_lossy(&output.stdout).trim().to_string() } else { said };
        Err(format!("{tool} {}: {said}", args.first().unwrap_or(&"")))
    }

    /// `MACHINE\name`, the account the task runs as.
    fn this_account() -> Result<String, String> {
        let mut buffer = [0u16; 512];
        let mut len = buffer.len() as u32;
        // SAFETY: the buffer and its length in characters.
        if unsafe { GetUserNameExW(NameSamCompatible, buffer.as_mut_ptr(), &mut len) } == 0 {
            return Err(format!("Couldn't tell which account this is (error {}).", unsafe { GetLastError() }));
        }
        Ok(String::from_utf16_lossy(&buffer[..len as usize]))
    }

    fn register(name: &str, xml: &str, file: &Path) -> Result<(), String> {
        std::fs::write(file, utf16_file(xml)).map_err(|e| format!("Couldn't write the task: {e}"))?;
        let file_text = file.to_string_lossy().to_string();
        let made = run("schtasks.exe", &["/Create", "/F", "/TN", name, "/XML", &file_text]);
        let _ = std::fs::remove_file(file);
        made
    }

    /// Starts the sign-in task now. A task the person owns runs on their word, with no prompt.
    pub fn start_task() -> Result<(), String> {
        run("schtasks.exe", &["/Run", "/TN", TASK])
    }

    fn note_path() -> PathBuf {
        crate::settings::config_dir().join(NOTE_NAME)
    }

    fn leave_note(note: &str) {
        crate::settings::log_note(note);
        let _ = std::fs::create_dir_all(crate::settings::config_dir());
        let _ = std::fs::write(note_path(), note);
    }

    struct State {
        busy: bool,
        note: Option<String>,
    }

    static STATE: Mutex<State> = Mutex::new(State { busy: false, note: None });

    fn state() -> std::sync::MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn status() -> Status {
        let state = state();
        let note = state.note.clone().or_else(|| std::fs::read_to_string(note_path()).ok().filter(|n| !n.trim().is_empty()));
        Status { on: is_on(), elevated: elevated(), busy: state.busy, note }
    }

    pub fn status_json() -> serde_json::Value {
        serde_json::to_value(status()).unwrap_or_default()
    }

    /// Runs `exe` with administrator rights, through Windows' prompt, and waits for it. `Err(true)`
    /// is a prompt that was turned down.
    pub fn run_elevated(exe: &Path, args: &str) -> Result<u32, bool> {
        let (verb, file, params) = (wide("runas".as_ref()), wide(exe.as_os_str()), wide(args.as_ref()));
        // SAFETY: a zeroed struct is a valid empty request; every pointer outlives the call.
        unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = params.as_ptr();
            info.nShow = SW_HIDE;
            if ShellExecuteExW(&mut info) == 0 {
                return Err(GetLastError() == ERROR_CANCELLED);
            }
            if info.hProcess.is_null() {
                return Err(false);
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 1;
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            Ok(code)
        }
    }

    /// Copies `from` over `to`, by way of a `.new` file renamed into place.
    fn copy_over(from: &Path, to: &Path) -> std::io::Result<()> {
        let mut staged = to.as_os_str().to_owned();
        staged.push(".new");
        let staged = PathBuf::from(staged);
        std::fs::copy(from, &staged)?;
        std::fs::rename(&staged, to).inspect_err(|_| {
            let _ = std::fs::remove_file(&staged);
        })
    }

    fn keep_trying<T>(mut what: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
        let started = Instant::now();
        loop {
            match what() {
                Ok(done) => return Ok(done),
                Err(e) if started.elapsed() >= LET_GO_WITHIN => return Err(e),
                Err(_) => std::thread::sleep(TRY_AGAIN),
            }
        }
    }

    /// The service's answer to `set_admin_windows`. The work happens in an elevated copy of this
    /// exe; this one waits for it on a thread of its own, and is usually stopped by it.
    pub fn request(on: bool) -> String {
        let is_on = is_on();
        if !needs_change(on, is_on, elevated()) {
            return crate::settings::OK_RESPONSE.to_string();
        }
        {
            let mut state = state();
            if state.busy {
                return r#"{"ok":false,"error":"Already waiting for the administrator prompt."}"#.to_string();
            }
            state.busy = true;
            state.note = None;
        }
        let _ = std::fs::remove_file(note_path());
        let spawned = std::thread::Builder::new().name("mesh-kvm-admin".into()).spawn(move || {
            let outcome = helper_for(on, is_on).and_then(|exe| {
                let mode = if on { Mode::On } else { Mode::Off };
                crate::settings::log_note(&format!("Asking for administrator rights to turn {} Control administrator windows.", mode.word()));
                match run_elevated(&exe, &format!("{FLAG} {}", mode.word())) {
                    Ok(0) => Ok(()),
                    Ok(_) => Err(failure_note(std::fs::read_to_string(note_path()).ok(), false)),
                    Err(declined) => Err(failure_note(None, declined)),
                }
            });
            let mut state = state();
            state.busy = false;
            if let Err(note) = outcome {
                crate::settings::log_note(&note);
                state.note = Some(note);
            }
        });
        if spawned.is_err() {
            state().busy = false;
            return r#"{"ok":false,"error":"Couldn't start the change."}"#.to_string();
        }
        crate::settings::OK_RESPONSE.to_string()
    }

    /// Which exe does the work. Turning on, it's this one, which the helper copies. Turning off,
    /// it's the copy in the person's own folder, brought up to date with the protected one first:
    /// the protected folder can't be removed while something runs from it.
    fn helper_for(on: bool, is_on: bool) -> Result<PathBuf, String> {
        let running = crate::app::launch::running_exe().map_err(|e| format!("Couldn't find this exe: {e}"))?;
        if on {
            return Ok(running);
        }
        let user = install::user_exe().ok_or("Couldn't find where mesh-kvm is installed.")?;
        if is_on && !install::is_installed_copy(&running, &user) {
            if let Some(dir) = user.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            copy_over(&running, &user).map_err(|e| format!("Couldn't copy mesh-kvm back to {}: {e}", user.display()))?;
        }
        Ok(user)
    }

    /// `--admin-windows on|off|remove`, run with administrator rights. Returns the exit code.
    pub fn run_helper(mode: Mode) -> i32 {
        if !elevated() {
            leave_note("Control administrator windows needs administrator rights, and this copy doesn't have them.");
            return 1;
        }
        let _ = std::fs::remove_file(note_path());
        let done = match mode {
            Mode::On => turn_on(),
            Mode::Off => turn_off(true),
            Mode::Remove => turn_off(false),
        };
        match done {
            Ok(()) => {
                crate::settings::log_note(&format!("Control administrator windows is {}.", if mode == Mode::On { "on" } else { "off" }));
                0
            }
            Err(note) => {
                leave_note(&note);
                1
            }
        }
    }

    fn turn_on() -> Result<(), String> {
        let this = crate::app::launch::running_exe().map_err(|e| format!("Couldn't find this exe: {e}"))?;
        let folder = admin_folder().ok_or("Couldn't find the Program Files folder.")?;
        let exe = folder.join("mesh-kvm.exe");
        let fresh = !exe.exists();
        std::fs::create_dir_all(&folder).map_err(|e| format!("Couldn't make {}: {e}", folder.display()))?;
        let undo = |why: String| {
            if fresh {
                let _ = run("schtasks.exe", &["/Delete", "/F", "/TN", TASK]);
                let _ = std::fs::remove_dir_all(&folder);
            }
            why
        };
        let mut stopped = false;
        // The protected copy may be running: then it's stopped, and lets go.
        if !install::is_installed_copy(&this, &exe) && copy_over(&this, &exe).is_err() {
            crate::quit::everything_here();
            stopped = true;
            keep_trying(|| copy_over(&this, &exe)).map_err(|e| undo(format!("Couldn't copy mesh-kvm to {}: {e}", folder.display())))?;
        }
        let script = folder.join(LOGIN_SCRIPT);
        write_login_script(&exe, &script).map_err(|e| undo(format!("Couldn't write {}: {e}", script.display())))?;
        let account = this_account().map_err(undo)?;
        let wscript = system_tool("wscript.exe");
        let xml = task_xml(&account, &wscript.to_string_lossy(), &script.to_string_lossy(), true, true);
        register(TASK, &xml, &folder.join("task.xml")).map_err(undo)?;

        if !stopped {
            crate::quit::everything_here();
        }
        // Starting at sign-in is the task's job now, and it does it whatever that setting said.
        let _ = std::fs::remove_file(crate::settings::autostart_disabled_marker());
        crate::platform::windows::write_launchers_for(&exe, true);
        match start_task() {
            Ok(()) if service_answers_within(TASK_STARTS_WITHIN) => {}
            Ok(()) => {
                crate::settings::log_note("The sign-in task didn't start mesh-kvm, so it's started directly.");
                start_directly(&exe);
            }
            Err(why) => {
                crate::settings::log_note(&format!("The sign-in task didn't start ({why}), so mesh-kvm is started directly."));
                start_directly(&exe);
            }
        }
        Ok(())
    }

    fn service_answers_within(time: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < time {
            if matches!(crate::webui::http_call("127.0.0.1", "GET", "/api/local", ""), Ok((200, _))) {
                return true;
            }
            std::thread::sleep(TRY_AGAIN);
        }
        false
    }

    /// The login script beside the protected copy. The update marker stays with the settings.
    pub fn write_login_script(exe: &Path, script: &Path) -> std::io::Result<()> {
        let markers = crate::settings::config_dir();
        let text = crate::app::launch::windows_vbs_with_markers(&exe.to_string_lossy(), None, &markers.to_string_lossy());
        std::fs::write(script, text)
    }

    fn start_directly(exe: &Path) {
        for args in [vec!["--role".to_string(), crate::platform::ROLE.to_string()], vec!["--tray".to_string()]] {
            if let Err(e) = crate::platform::detach::spawn(exe, &args, &[]) {
                crate::settings::log_note(&format!("Couldn't start {}: {e}", exe.display()));
            }
        }
    }

    fn turn_off(start_again: bool) -> Result<(), String> {
        crate::quit::everything_here();
        if let Err(why) = run("schtasks.exe", &["/Delete", "/F", "/TN", TASK]) {
            // Gone already is fine; anything else would leave it starting at sign-in.
            if run("schtasks.exe", &["/Query", "/TN", TASK]).is_ok() {
                return Err(format!("Couldn't remove the sign-in task. {why}"));
            }
        }
        let user = install::user_exe().ok_or("Couldn't find where mesh-kvm is installed.")?;
        if let (false, Some(admin)) = (user.exists(), admin_exe()) {
            if let Some(dir) = user.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            copy_over(&admin, &user).map_err(|e| format!("Couldn't copy mesh-kvm back to {}: {e}", user.display()))?;
        }
        if let Some(folder) = admin_folder().filter(|f| f.exists()) {
            keep_trying(|| std::fs::remove_dir_all(&folder)).map_err(|e| format!("Couldn't remove {}: {e}", folder.display()))?;
        }
        if !start_again {
            return Ok(());
        }
        crate::platform::windows::write_launchers_for(&user, false);
        start_unelevated(&user);
        Ok(())
    }

    /// This process has administrator rights, and whatever it starts would too. A task that runs
    /// once without them starts mesh-kvm as the person would.
    fn start_unelevated(exe: &Path) {
        let started = (|| -> Result<(), String> {
            let dir = crate::settings::config_dir();
            let script = dir.join("mesh-kvm-start.vbs");
            let text = crate::app::launch::windows_vbs(&exe.to_string_lossy(), None);
            std::fs::write(&script, text).map_err(|e| e.to_string())?;
            let account = this_account()?;
            let xml = task_xml(&account, &system_tool("wscript.exe").to_string_lossy(), &script.to_string_lossy(), false, false);
            register(START_TASK, &xml, &dir.join("start-task.xml"))?;
            let ran = run("schtasks.exe", &["/Run", "/TN", START_TASK]);
            let answered = ran.is_ok() && service_answers_within(TASK_STARTS_WITHIN);
            let _ = run("schtasks.exe", &["/Delete", "/F", "/TN", START_TASK]);
            let _ = std::fs::remove_file(&script);
            ran?;
            if answered { Ok(()) } else { Err("the task didn't start it".to_string()) }
        })();
        if let Err(why) = started {
            crate::settings::log_note(&format!("Couldn't start mesh-kvm without administrator rights ({why}), so it runs with them until the next sign-in."));
            start_directly(exe);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_starts_the_login_script_as_administrator_at_sign_in() {
        let xml = task_xml(r"LAPTOP\bread", r"C:\Windows\System32\wscript.exe", r"C:\Program Files\mesh-kvm\mesh-kvm-login.vbs", true, true);
        assert!(xml.contains(r"<LogonTrigger><Enabled>true</Enabled><UserId>LAPTOP\bread</UserId></LogonTrigger>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains(r#"<Command>C:\Windows\System32\wscript.exe</Command><Arguments>"C:\Program Files\mesh-kvm\mesh-kvm-login.vbs"</Arguments>"#));
        // Task Scheduler's own defaults would run it slowly and stop it after three days.
        assert!(xml.contains("<Priority>4</Priority>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
    }

    #[test]
    fn the_start_task_has_no_rights_and_no_trigger() {
        let xml = task_xml("A\\b", "w.exe", "s.vbs", false, false);
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<Triggers/>"));
        assert!(!xml.contains("LogonTrigger"));
    }

    #[test]
    fn names_are_escaped_in_the_task() {
        let xml = task_xml("A&B\\<c>", "w.exe", "s.vbs", true, true);
        assert!(xml.contains("A&amp;B\\&lt;c&gt;"));
    }

    #[test]
    fn the_task_file_is_utf16_with_a_byte_order_mark() {
        assert_eq!(utf16_file("<a/>"), vec![0xFF, 0xFE, b'<', 0, b'a', 0, b'/', 0, b'>', 0]);
    }

    #[test]
    fn a_request_only_does_something_when_it_changes_something() {
        assert!(needs_change(true, false, false));
        assert!(!needs_change(true, true, true));
        assert!(needs_change(true, true, false), "on but not running as administrator starts it");
        assert!(needs_change(false, true, true));
        assert!(!needs_change(false, false, false));
    }

    #[test]
    fn a_turned_down_prompt_says_so_and_a_failure_says_why() {
        assert!(failure_note(Some("ignored".into()), true).contains("turned down"));
        assert_eq!(failure_note(Some("Couldn't remove it.".into()), false), "Couldn't remove it.");
        assert!(failure_note(Some("  ".into()), false).contains("log"));
        assert!(failure_note(None, false).contains("log"));
    }

    #[test]
    fn modes_round_trip() {
        for mode in [Mode::On, Mode::Off, Mode::Remove] {
            assert_eq!(Mode::parse(mode.word()), Some(mode));
        }
        assert_eq!(Mode::parse("yes"), None);
    }
}
