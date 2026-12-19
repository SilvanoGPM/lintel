//! Portas TCP em escuta e processos de dev (Windows e WSL), quem é de qual projeto, e encerrar.
//!
//! - **Windows:** `GetExtendedTcpTable` (IPv4 e IPv6, só quem escuta) + snapshot de processos
//!   (Toolhelp). Dos processos que interessam (os que escutam, os runtimes de dev e os pais
//!   deles) lê o caminho, a linha de comando e a pasta atual (pelo PEB), com cache por PID.
//! - **WSL:** um script com `ss -ltnpH`, `ps` e `ls -l /proc/*/cwd` (só distros já rodando).
//!
//! Um "serviço" é o processo que escuta (ou o runtime) mais a árvore de que ele faz parte: a
//! raiz é o ancestral mais alto que ainda é runtime/wrapper (ex.: `npm run dev` → `node vite`),
//! parando em shells, terminais e editores. Encerrar derruba essa árvore sem fechar o terminal.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{Ipv4Addr, Ipv6Addr};

use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetProcessTimes, IsWow64Process, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_BASIC_INFORMATION,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
};
use windows::core::PWSTR;

use crate::paths::{inside_linux, inside_windows, Location};
use crate::shell;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Host {
    Windows,
    Wsl(String),
}

impl Host {
    /// "w" ou "l:Ubuntu" (vai nos ids das ações).
    pub fn code(&self) -> String {
        match self {
            Host::Windows => "w".into(),
            Host::Wsl(d) => format!("l:{d}"),
        }
    }
    pub fn parse(code: &str) -> Option<Host> {
        match code {
            "w" => Some(Host::Windows),
            _ => code.strip_prefix("l:").map(|d| Host::Wsl(d.to_string())),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Nome do executável sem extensão, em minúsculas ("node").
    pub exe: String,
    pub path: String,
    pub cmdline: String,
    pub cwd: String,
    /// Sessão 0 (serviços) ou PID do sistema.
    pub system: bool,
    /// Sem acesso aos detalhes (processo de administrador ou de outro usuário).
    pub denied: bool,
    /// Momento em que começou (para não confundir PIDs reaproveitados).
    pub created: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listener {
    pub port: u16,
    pub addr: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub procs: HashMap<u32, Proc>,
    pub listeners: Vec<Listener>,
}

/// Uma linha da lista: o processo que escuta (ou o runtime) e a árvore dele.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub host: Host,
    pub pid: u32,
    /// Raiz da árvore que "encerrar" derruba.
    pub root: u32,
    pub ports: Vec<u16>,
    pub addr: String,
    pub exe: String,
    pub label: String,
    pub cwd: String,
    pub protected: bool,
    pub system: bool,
    pub denied: bool,
}

// --- Listas de nomes --------------------------------------------------------------------------

/// Runtimes/wrappers de dev: entram na lista mesmo sem porta, e a raiz de um serviço sobe por eles.
const RUNTIMES: &[&str] = &[
    "node", "nodejs", "bun", "deno", "npm", "npx", "pnpm", "yarn", "python", "python3", "pythonw", "py", "uv", "uvicorn",
    "gunicorn", "flask", "java", "javaw", "dotnet", "ruby", "rails", "puma", "php", "php-cgi", "go", "air", "cargo",
    "beam.smp", "erl", "elixir", "mix", "tsx", "ts-node", "nodemon", "vite", "next-server",
];

/// Onde a raiz para: shells, terminais, editores e o sistema.
const STOPS: &[&str] = &[
    "cmd", "powershell", "pwsh", "bash", "sh", "zsh", "fish", "dash", "tmux", "screen", "wsl", "wslhost", "wslrelay",
    "windowsterminal", "openconsole", "conhost", "explorer", "services", "svchost", "wininit", "init", "systemd", "sshd",
    "login", "sudo", "su", "code", "cursor", "zed", "idea64", "webstorm64", "pycharm64", "goland64", "rider64", "clion64",
    "rustrover64", "studio64", "devenv", "sublime_text", "windsurf", "lintel", "dynamic-island",
];

/// Shells que um runtime cria no meio do caminho (`npm` roda scripts por um shell).
const SHELLS: &[&str] = &["cmd", "sh", "bash", "dash", "powershell", "pwsh"];

const EDITORS: &[&str] = &[
    "code", "cursor", "zed", "idea64", "webstorm64", "pycharm64", "goland64", "rider64", "clion64", "rustrover64",
    "studio64", "devenv", "sublime_text", "windsurf",
];

/// Nunca encerrar daqui.
const PROTECTED: &[&str] = &[
    "system", "registry", "smss", "csrss", "wininit", "winlogon", "services", "lsass", "svchost", "spoolsv", "dwm",
    "explorer", "com.docker.backend", "com.docker.build", "com.docker.service", "docker desktop", "wslrelay", "wslhost",
    "wslservice", "vmmem", "vmcompute", "lintel", "dynamic-island", "init", "systemd",
];

/// Pedaços de caminho de processos que são do editor (servidores remotos, extensões).
const EDITOR_PARTS: &[&str] = &[
    ".vscode-server", ".cursor-server", ".zed_server", ".vscode/extensions", ".vscode\\extensions", "microsoft vs code",
    "\\resources\\app\\", ".windsurf-server",
];

fn is(list: &[&str], exe: &str) -> bool {
    list.iter().any(|x| x.eq_ignore_ascii_case(exe))
}

fn is_runtime(exe: &str) -> bool {
    is(RUNTIMES, exe) || exe.starts_with("python3.")
}

fn editor_owned(p: &Proc) -> bool {
    let hay = format!("{} {}", p.path, p.cmdline).to_lowercase();
    EDITOR_PARTS.iter().any(|part| hay.contains(part))
}

pub fn is_protected(p: &Proc) -> bool {
    p.system || p.pid <= 4 || is(PROTECTED, &p.exe) || is(EDITORS, &p.exe) || p.exe.starts_with("island-")
}

// --- Árvore -----------------------------------------------------------------------------------

impl Table {
    fn parent(&self, p: &Proc) -> Option<&Proc> {
        let parent = self.procs.get(&p.ppid)?;
        // PID reaproveitado: o "pai" nasceu depois do filho.
        (parent.pid != p.pid && (parent.created == 0 || p.created == 0 || parent.created <= p.created)).then_some(parent)
    }

    /// Ancestrais (do pai para cima), até 12.
    fn ancestors(&self, pid: u32) -> Vec<&Proc> {
        let mut out = Vec::new();
        let Some(mut cur) = self.procs.get(&pid) else { return out };
        while let Some(parent) = self.parent(cur) {
            if out.len() >= 12 || out.iter().any(|p: &&Proc| p.pid == parent.pid) {
                break;
            }
            out.push(parent);
            cur = parent;
        }
        out
    }

    /// Raiz do serviço: sobe enquanto o pai for runtime/wrapper (e não shell/editor/sistema).
    /// Um shell no meio de dois runtimes (no Windows, `npm` → `cmd /c vite` → `node`) é
    /// atravessado: foi o runtime que o criou.
    pub fn root_of(&self, pid: u32) -> u32 {
        let up = self.ancestors(pid);
        let mut root = pid;
        let mut i = 0;
        while let Some(p) = up.get(i) {
            if p.system {
                break;
            }
            if is_runtime(&p.exe) {
                root = p.pid;
            } else if !(is(SHELLS, &p.exe) && up.get(i + 1).is_some_and(|gp| is_runtime(&gp.exe) && !gp.system)) {
                break;
            }
            i += 1;
        }
        root
    }

    /// O primeiro "dono" acima é um editor (e não um shell)? Language servers, extensões…
    fn launched_by_editor(&self, pid: u32) -> bool {
        for parent in self.ancestors(pid) {
            if is(EDITORS, &parent.exe) {
                return true;
            }
            if is(STOPS, &parent.exe) {
                return false;
            }
        }
        false
    }

    /// A árvore de `root`, dos mais fundos para a raiz.
    pub fn tree(&self, root: u32) -> Vec<u32> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for p in self.procs.values() {
            if p.pid != p.ppid {
                if let Some(parent) = self.parent(p) {
                    children.entry(parent.pid).or_default().push(p.pid);
                }
            }
        }
        let mut order = Vec::new();
        let mut stack = vec![(root, 0usize)];
        let mut seen = HashSet::new();
        while let Some((pid, depth)) = stack.pop() {
            if !seen.insert(pid) || depth > 32 {
                continue;
            }
            order.push((depth, pid));
            for &c in children.get(&pid).map(Vec::as_slice).unwrap_or(&[]) {
                stack.push((c, depth + 1));
            }
        }
        order.sort_by(|a, b| b.0.cmp(&a.0));
        order.into_iter().map(|(_, pid)| pid).collect()
    }
}

/// `hay` cita o caminho `root` (seguido de separador, aspas, espaço ou fim)?
fn mentions(hay: &str, root: &str, sep: char, ci: bool) -> bool {
    let root = root.trim_end_matches(sep);
    if root.len() < 4 {
        return false;
    }
    let (h, r) = if ci { (hay.to_lowercase(), root.to_lowercase()) } else { (hay.to_string(), root.to_string()) };
    let h = if sep == '\\' { h.replace('/', "\\") } else { h };
    let mut from = 0;
    while let Some(i) = h[from..].find(&r) {
        let end = from + i + r.len();
        match h[end..].chars().next() {
            None => return true,
            Some(c) if c == sep || c == '"' || c == '\'' || c.is_whitespace() => return true,
            _ => from = end,
        }
    }
    false
}

/// O processo trabalha dentro do projeto?
pub fn in_project(p: &Proc, host: &Host, root: &Location) -> bool {
    match (host, root) {
        (Host::Windows, Location::Windows(r)) => {
            (!p.cwd.is_empty() && inside_windows(&p.cwd, r))
                || (!p.path.is_empty() && inside_windows(&p.path, r))
                || mentions(&p.cmdline, r, '\\', true)
        }
        (Host::Wsl(d), Location::Wsl { distro, path }) if d.eq_ignore_ascii_case(distro) => {
            (!p.cwd.is_empty() && inside_linux(&p.cwd, path)) || mentions(&p.cmdline, path, '/', false)
        }
        _ => false,
    }
}

fn display_addr(addr: &str) -> String {
    match addr {
        "0.0.0.0" | "::" | "[::]" | "*" => "todas as interfaces".into(),
        "127.0.0.1" | "::1" | "[::1]" => "só local".into(),
        a => a.trim_matches(['[', ']']).to_string(),
    }
}

/// Serviços de uma tabela. Com `project`, só os do projeto (e sem os do editor).
pub fn services(table: &Table, host: &Host, project: Option<&Location>) -> Vec<Service> {
    let belongs = |pid: u32, root: u32| -> bool {
        let Some(project) = project else { return true };
        // Do processo até a raiz do serviço (inclusive), sem passar dela.
        let mut chain = vec![pid];
        if root != pid {
            for p in table.ancestors(pid) {
                chain.push(p.pid);
                if p.pid == root {
                    break;
                }
            }
        }
        chain.iter().filter_map(|p| table.procs.get(p)).any(|p| in_project(p, host, project))
    };
    let mut by_pid: HashMap<u32, (BTreeSet<u16>, String)> = HashMap::new();
    for l in &table.listeners {
        let e = by_pid.entry(l.pid).or_insert_with(|| (BTreeSet::new(), l.addr.clone()));
        e.0.insert(l.port);
        // Prefere o endereço mais aberto (0.0.0.0) para mostrar.
        if matches!(l.addr.as_str(), "0.0.0.0" | "*") {
            e.1 = l.addr.clone();
        }
    }
    let make = |pid: u32, root: u32, ports: Vec<u16>, addr: String| -> Option<Service> {
        let p = table.procs.get(&pid)?;
        Some(Service {
            host: host.clone(),
            pid,
            root,
            ports,
            addr: display_addr(&addr),
            exe: if p.exe.is_empty() { format!("PID {pid}") } else { p.exe.clone() },
            label: label(&p.exe, &p.cmdline),
            cwd: p.cwd.clone(),
            protected: is_protected(p) || table.procs.get(&root).is_some_and(is_protected),
            system: p.system || p.pid <= 4,
            denied: p.denied,
        })
    };
    let mut out: Vec<Service> = Vec::new();
    let mut roots_with_ports = HashSet::new();
    for (&pid, (ports, addr)) in &by_pid {
        let root = table.root_of(pid);
        if project.is_some() && (!belongs(pid, root) || table.procs.get(&pid).is_some_and(editor_owned)) {
            continue;
        }
        if let Some(s) = make(pid, root, ports.iter().copied().collect(), addr.clone()) {
            roots_with_ports.insert(root);
            out.push(s);
        }
    }
    // Runtimes de dev sem porta (um por árvore; nada do editor nem do sistema).
    let mut roots_done = HashSet::new();
    let mut idle: Vec<&Proc> = table.procs.values().filter(|p| is_runtime(&p.exe) && !p.system).collect();
    idle.sort_by_key(|p| p.pid);
    for p in idle {
        let root = table.root_of(p.pid);
        if roots_with_ports.contains(&root) || !roots_done.insert(root) || editor_owned(p) || table.launched_by_editor(p.pid) {
            continue;
        }
        if project.is_some() && !belongs(p.pid, root) {
            continue;
        }
        // Mostra o processo de baixo (o que trabalha), mas encerra a árvore.
        if let Some(s) = make(p.pid, root, Vec::new(), String::new()) {
            out.push(s);
        }
    }
    out.sort_by(|a, b| {
        let ka = (a.ports.is_empty(), a.ports.first().copied().unwrap_or(0), a.pid);
        let kb = (b.ports.is_empty(), b.ports.first().copied().unwrap_or(0), b.pid);
        ka.cmp(&kb)
    });
    out
}

// --- Rótulo -----------------------------------------------------------------------------------

/// Divide uma linha de comando (aspas duplas agrupam).
pub fn tokenize(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in cmd.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            c => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn file_stem(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let lower = file.to_lowercase();
    for ext in [".exe", ".js", ".cjs", ".mjs", ".ts", ".py", ".jar", ".dll"] {
        if lower.ends_with(ext) {
            return file[..file.len() - ext.len()].to_string();
        }
    }
    file.to_string()
}

/// Nome curto de um script do Node: o pacote dele (para `node_modules\.bin\..\@escopo\pacote\dist\index.js`),
/// a pasta do projeto para `index.js`/`main.js` genéricos, ou o nome do arquivo.
fn script_name(script: &str) -> String {
    let stem = file_stem(script);
    let generic = ["cli", "index", "bin", "main", "run", "start"].contains(&stem.to_lowercase().as_str());
    let norm = script.replace('\\', "/");
    let comps: Vec<&str> = norm.split('/').filter(|c| !c.is_empty() && *c != "." && *c != ".." && *c != ".bin").collect();
    let name = if let Some(i) = comps.iter().rposition(|c| c.eq_ignore_ascii_case("node_modules")) {
        let first = comps.get(i + 1).copied().unwrap_or("");
        let pkg = if first.starts_with('@') { comps.get(i + 2).copied().unwrap_or(first) } else { first };
        if generic && !pkg.is_empty() {
            pkg.to_string()
        } else {
            stem
        }
    } else if generic && comps.len() >= 2 {
        // ".../api/dist/main.js" → "api".
        let skip = ["dist", "build", "lib", "src", "out", "bin", "server"];
        comps[..comps.len() - 1].iter().rev().find(|c| !skip.contains(&c.to_lowercase().as_str())).map_or(stem, |c| c.to_string())
    } else {
        stem
    };
    match name.to_lowercase().as_str() {
        "npm-cli" => "npm".into(),
        "npx-cli" => "npx".into(),
        "pnpm" | "pnpm.cjs" => "pnpm".into(),
        "yarn" | "yarn.cjs" => "yarn".into(),
        _ => name,
    }
}

/// "npm run dev", "pnpm dev", ou o pacote de um `npx`/`npm exec` ("desktop-commander").
fn pm_label(pm: &str, args: &[&str]) -> String {
    let short = |spec: &str| -> String {
        let no_version = match spec.strip_prefix('@') {
            Some(rest) => format!("@{}", rest.split('@').next().unwrap_or(rest)),
            None => spec.split('@').next().unwrap_or(spec).to_string(),
        };
        no_version.rsplit('/').next().unwrap_or(&no_version).to_string()
    };
    match args.first().copied() {
        _ if pm == "npx" => args.first().map_or_else(|| pm.to_string(), |s| short(s)),
        Some("exec" | "x" | "dlx") => args.get(1).map_or_else(|| pm.to_string(), |s| short(s)),
        Some("run" | "run-script") => match args.get(1) {
            Some(script) => format!("{pm} run {script}"),
            None => pm.to_string(),
        },
        Some(sub) if SUBCOMMANDS.contains(&sub) || pm != "npm" && !sub.contains(['/', '\\']) => format!("{pm} {sub}"),
        _ => pm.to_string(),
    }
}

const SUBCOMMANDS: &[&str] = &[
    "dev", "start", "serve", "server", "run", "watch", "preview", "develop", "test", "build", "runserver", "start:dev",
    "start:debug", "up",
];

/// Nome curto do que o processo roda: "vite", "next dev", "npm run dev", "http.server"…
pub fn label(exe: &str, cmdline: &str) -> String {
    let toks = tokenize(cmdline);
    let args: Vec<&str> = toks.iter().skip(1).map(String::as_str).collect();
    let e = exe.to_lowercase();
    let plain = || if exe.is_empty() { "?".to_string() } else { exe.to_string() };
    match e.as_str() {
        "node" | "nodejs" | "bun" | "deno" => {
            if args.iter().take_while(|a| a.starts_with('-')).any(|a| ["-e", "--eval", "-p", "--print"].contains(a)) {
                return format!("{exe} -e");
            }
            let mut rest = args.iter().copied().filter(|a| !a.starts_with('-'));
            let mut script = match rest.next() {
                Some(s) => s,
                None => return plain(),
            };
            if e == "deno" && script == "run" {
                script = match rest.next() {
                    Some(s) => s,
                    None => return plain(),
                };
            }
            let name = script_name(script);
            let rest: Vec<&str> = rest.collect();
            if ["npm", "npx", "pnpm", "yarn"].contains(&name.as_str()) {
                return pm_label(&name, &rest);
            }
            let mut out = name;
            if let Some(sub) = rest.first().filter(|s| SUBCOMMANDS.contains(s)) {
                out.push(' ');
                out.push_str(sub);
            }
            out
        }
        "npm" | "npx" | "pnpm" | "yarn" => {
            let rest: Vec<&str> = args.iter().copied().filter(|a| !a.starts_with('-')).collect();
            pm_label(&e, &rest)
        }
        "python" | "python3" | "pythonw" | "py" => {
            if let Some(i) = args.iter().position(|a| *a == "-m") {
                let module = args.get(i + 1).copied().unwrap_or("python");
                return module.to_string();
            }
            let mut rest = args.iter().copied().filter(|a| !a.starts_with('-'));
            match rest.next() {
                Some(script) => {
                    let mut out = script.rsplit(['\\', '/']).next().unwrap_or(script).to_string();
                    if let Some(sub) = rest.next().filter(|s| SUBCOMMANDS.contains(s)) {
                        out.push(' ');
                        out.push_str(sub);
                    }
                    out
                }
                None => plain(),
            }
        }
        "java" | "javaw" => {
            if let Some(i) = args.iter().position(|a| *a == "-jar") {
                if let Some(jar) = args.get(i + 1) {
                    return jar.rsplit(['\\', '/']).next().unwrap_or(jar).to_string();
                }
            }
            let joined = cmdline.to_lowercase();
            if joined.contains("org.gradle") {
                return "gradle".into();
            }
            if joined.contains("plexus-classworlds") || joined.contains("org.codehaus.plexus") {
                return "maven".into();
            }
            let mut skip = false;
            for a in &args {
                if skip {
                    skip = false;
                    continue;
                }
                if ["-cp", "-classpath", "--class-path", "-p", "--module-path"].contains(a) {
                    skip = true;
                    continue;
                }
                if a.starts_with('-') {
                    continue;
                }
                return a.rsplit('.').next().unwrap_or(a).to_string();
            }
            plain()
        }
        "dotnet" => match args.iter().find(|a| !a.starts_with('-')) {
            Some(a) if a.to_lowercase().ends_with(".dll") => file_stem(a),
            Some(a) if SUBCOMMANDS.contains(a) => format!("dotnet {a}"),
            _ => plain(),
        },
        _ => plain(),
    }
}

// --- Windows ----------------------------------------------------------------------------------

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn filetime(ft: FILETIME) -> u64 {
    (ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64
}

#[derive(Clone, Default)]
struct Details {
    created: u64,
    path: String,
    cmdline: String,
    cwd: String,
    session: u32,
    denied: bool,
}

/// Lê o processo (com cache por PID + horário de início).
#[derive(Default)]
pub struct Scanner {
    cache: HashMap<u32, Details>,
}

fn created_of(h: HANDLE) -> u64 {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        if GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok() {
            filetime(c)
        } else {
            0
        }
    }
}

fn image_path(h: HANDLE) -> String {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }
}

/// Linha de comando (`ProcessCommandLineInformation`, só precisa de QUERY_LIMITED).
fn command_line(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u64; 1024];
    let mut ret = 0u32;
    unsafe {
        let mut status = NtQueryInformationProcess(h, PROCESSINFOCLASS(60), buf.as_mut_ptr() as _, (buf.len() * 8) as u32, &mut ret);
        if status.0 as u32 == 0xC000_0004 && ret as usize > buf.len() * 8 {
            buf = vec![0u64; ret as usize / 8 + 1];
            status = NtQueryInformationProcess(h, PROCESSINFOCLASS(60), buf.as_mut_ptr() as _, (buf.len() * 8) as u32, &mut ret);
        }
        if status.is_err() {
            return None;
        }
        // UNICODE_STRING { Length: u16, MaximumLength: u16, Buffer: *const u16 } no começo.
        let base = buf.as_ptr() as *const u8;
        let len = *(base as *const u16) as usize / 2;
        let ptr = *(base.add(8) as *const *const u16);
        if ptr.is_null() || len == 0 {
            return Some(String::new());
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)))
    }
}

/// Pasta atual do processo, lida no PEB (só processos de 64 bits que dá para ler).
fn current_dir(pid: u32) -> Option<String> {
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?);
        let mut wow = windows::core::BOOL(0);
        if IsWow64Process(h.0, &mut wow).is_ok() && wow.as_bool() {
            return None;
        }
        let mut pbi = PROCESS_BASIC_INFORMATION::default();
        let mut ret = 0u32;
        let status = NtQueryInformationProcess(
            h.0,
            PROCESSINFOCLASS(0),
            &mut pbi as *mut _ as _,
            std::mem::size_of::<PROCESS_BASIC_INFORMATION>() as u32,
            &mut ret,
        );
        if status.is_err() || pbi.PebBaseAddress.is_null() {
            return None;
        }
        let read = |addr: u64, out: *mut core::ffi::c_void, size: usize| -> bool {
            ReadProcessMemory(h.0, addr as _, out, size, None).is_ok()
        };
        // PEB+0x20 = ProcessParameters; +0x38 = CurrentDirectory.DosPath (UNICODE_STRING).
        let mut params = 0u64;
        if !read(pbi.PebBaseAddress as u64 + 0x20, &mut params as *mut _ as _, 8) || params == 0 {
            return None;
        }
        let mut us = [0u8; 16];
        if !read(params + 0x38, us.as_mut_ptr() as _, 16) {
            return None;
        }
        let len = u16::from_le_bytes([us[0], us[1]]) as usize;
        let buffer = u64::from_le_bytes(us[8..16].try_into().ok()?);
        if len == 0 || len > 4096 || buffer == 0 {
            return None;
        }
        let mut text = vec![0u16; len / 2];
        if !read(buffer, text.as_mut_ptr() as _, len) {
            return None;
        }
        Some(String::from_utf16_lossy(&text).trim_end_matches('\\').to_string())
    }
}

impl Scanner {
    fn details(&mut self, pid: u32) -> Details {
        let Some(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok() }) else {
            let mut session = 0u32;
            let _ = unsafe { ProcessIdToSessionId(pid, &mut session) };
            return Details { denied: true, session, ..Default::default() };
        };
        let h = Handle(h);
        let created = created_of(h.0);
        if let Some(d) = self.cache.get(&pid) {
            if d.created == created {
                return d.clone();
            }
        }
        let mut session = 0u32;
        let _ = unsafe { ProcessIdToSessionId(pid, &mut session) };
        let path = image_path(h.0);
        let cmdline = command_line(h.0);
        let cwd = current_dir(pid);
        let d = Details {
            created,
            path,
            denied: cmdline.is_none(),
            cmdline: cmdline.unwrap_or_default(),
            cwd: cwd.unwrap_or_default(),
            session,
        };
        self.cache.insert(pid, d.clone());
        d
    }

    /// Portas e processos do Windows agora.
    pub fn windows(&mut self) -> Table {
        let mut table = Table { procs: snapshot(), listeners: listeners() };
        let mut wanted: HashSet<u32> = table.listeners.iter().map(|l| l.pid).collect();
        wanted.extend(table.procs.values().filter(|p| is_runtime(&p.exe)).map(|p| p.pid));
        // Os pais também (para achar a raiz e o projeto), até alguns níveis.
        let mut frontier: Vec<u32> = wanted.iter().copied().collect();
        for _ in 0..6 {
            let next: Vec<u32> =
                frontier.iter().filter_map(|pid| table.procs.get(pid).map(|p| p.ppid)).filter(|pp| wanted.insert(*pp)).collect();
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        for pid in wanted {
            if pid <= 4 {
                if let Some(p) = table.procs.get_mut(&pid) {
                    p.system = true;
                }
                continue;
            }
            let d = self.details(pid);
            if let Some(p) = table.procs.get_mut(&pid) {
                p.created = d.created;
                p.path = d.path;
                p.cmdline = d.cmdline;
                p.cwd = d.cwd;
                p.system = d.session == 0;
                p.denied = d.denied;
            }
        }
        let alive: HashSet<u32> = table.procs.keys().copied().collect();
        self.cache.retain(|pid, _| alive.contains(pid));
        table
    }
}

fn snapshot() -> HashMap<u32, Proc> {
    let mut out = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snap = Handle(snap);
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap.0, &mut entry).is_ok();
        while ok {
            let n = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..n]);
            let exe = file_stem(&name).to_lowercase();
            let pid = entry.th32ProcessID;
            out.insert(pid, Proc { pid, ppid: entry.th32ParentProcessID, exe, system: pid <= 4, ..Default::default() });
            ok = Process32NextW(snap.0, &mut entry).is_ok();
        }
    }
    out
}

fn listeners() -> Vec<Listener> {
    let mut out: Vec<Listener> = Vec::new();
    for af in [2u32, 23u32] {
        let mut size = 0u32;
        unsafe {
            let _ = GetExtendedTcpTable(None, &mut size, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if size == 0 {
                continue;
            }
            let mut buf = vec![0u32; size as usize / 4 + 64];
            size = (buf.len() * 4) as u32;
            if GetExtendedTcpTable(Some(buf.as_mut_ptr() as _), &mut size, false, af, TCP_TABLE_OWNER_PID_LISTENER, 0) != 0 {
                continue;
            }
            if af == 2 {
                let t = &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID);
                for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                    let port = (r.dwLocalPort as u16).swap_bytes();
                    let addr = Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()).to_string();
                    out.push(Listener { port, addr, pid: r.dwOwningPid });
                }
            } else {
                let t = &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID);
                for r in std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) {
                    let port = (r.dwLocalPort as u16).swap_bytes();
                    if out.iter().any(|l| l.pid == r.dwOwningPid && l.port == port) {
                        continue; // já veio pelo IPv4
                    }
                    let addr = Ipv6Addr::from(r.ucLocalAddr).to_string();
                    out.push(Listener { port, addr, pid: r.dwOwningPid });
                }
            }
        }
    }
    out
}

/// Encerra os PIDs (na ordem dada). Retorna quantos caíram ou o motivo de nenhum cair.
fn terminate(pids: &[u32]) -> Result<usize, String> {
    let mut done = 0;
    let mut denied = false;
    for &pid in pids {
        unsafe {
            match OpenProcess(PROCESS_TERMINATE, false, pid) {
                Ok(h) => {
                    let h = Handle(h);
                    if TerminateProcess(h.0, 1).is_ok() {
                        done += 1;
                    }
                }
                Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => denied = true,
                Err(_) => {}
            }
        }
    }
    match (done, denied) {
        (0, true) => Err("Acesso negado: o processo é de administrador.".into()),
        (0, false) => Err("O processo já tinha terminado.".into()),
        (n, _) => Ok(n),
    }
}

// --- WSL --------------------------------------------------------------------------------------

const WSL_SCRIPT: &str = "ss -ltnpH 2>/dev/null; echo @@PS; ps -u \"$(id -u)\" -o pid=,ppid=,args= 2>/dev/null; echo @@CWD; ls -l /proc/[0-9]*/cwd 2>/dev/null";

/// Tabela de uma distro do WSL (lida de dentro dela).
pub fn wsl(distro: &str) -> Option<Table> {
    let (_, out) = shell::wsl_sh(distro, WSL_SCRIPT)?;
    Some(parse_wsl(&out))
}

pub fn parse_wsl(out: &str) -> Table {
    let (ss, rest) = out.split_once("@@PS").unwrap_or((out, ""));
    let (ps, cwd) = rest.split_once("@@CWD").unwrap_or((rest, ""));
    let mut table = Table::default();
    for line in ps.lines() {
        // "pid ppid args…" (o `comm` pode ter espaços, então o nome vem do argv[0]).
        let mut it = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (it.next(), it.next()) else { continue };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<u32>(), ppid.parse::<u32>()) else { continue };
        let args: Vec<&str> = it.collect();
        let Some(argv0) = args.first() else { continue };
        let exe = argv0.rsplit('/').next().unwrap_or(argv0).trim_start_matches('-').trim_end_matches(':').to_lowercase();
        table.procs.insert(pid, Proc { pid, ppid, exe, cmdline: args.join(" "), ..Default::default() });
    }
    for line in cwd.lines() {
        let Some((left, target)) = line.split_once(" -> ") else { continue };
        let Some(i) = left.find("/proc/") else { continue };
        let Some(pid) = left[i + 6..].split('/').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if let Some(p) = table.procs.get_mut(&pid) {
            p.cwd = target.trim().to_string();
        }
    }
    for line in ss.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let local = cols[3];
        let Some((addr, port)) = local.rsplit_once(':') else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let addr = addr.split('%').next().unwrap_or(addr).to_string();
        let procs = cols[5..].join(" ");
        let mut from = 0;
        while let Some(i) = procs[from..].find("pid=") {
            let start = from + i + 4;
            let digits: String = procs[start..].chars().take_while(char::is_ascii_digit).collect();
            from = start + digits.len();
            if let Ok(pid) = digits.parse::<u32>() {
                if !table.listeners.iter().any(|l| l.pid == pid && l.port == port) {
                    table.listeners.push(Listener { port, addr: addr.clone(), pid });
                }
            }
        }
    }
    table
}

// --- Encerrar ---------------------------------------------------------------------------------

/// Encerra `root` e tudo abaixo dele (ou só `root`, com `tree` = false).
/// `table` deve ser uma leitura recente: um PID que não está nela não é encerrado.
pub fn kill(host: &Host, table: &Table, root: u32, tree: bool) -> Result<usize, String> {
    let Some(p) = table.procs.get(&root) else {
        return Err(format!("O processo {root} já não existe."));
    };
    if is_protected(p) {
        return Err(format!("{} é protegido: encerre por fora, se precisar.", p.exe));
    }
    let pids = if tree { table.tree(root) } else { vec![root] };
    match host {
        Host::Windows => terminate(&pids),
        Host::Wsl(distro) => {
            let list: Vec<String> = pids.iter().map(u32::to_string).collect();
            let script = format!("kill -TERM {} 2>/dev/null; sleep 0.3; kill -KILL {} 2>/dev/null; true", list.join(" "), list.join(" "));
            match shell::wsl_sh(distro, &script) {
                Some(_) => Ok(pids.len()),
                None => Err("Não foi possível falar com o WSL.".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotulos() {
        assert_eq!(label("node", r#""C:\Program Files\nodejs\node.exe" C:\p\app\node_modules\vite\bin\vite.js --port 5173"#), "vite");
        assert_eq!(label("node", r#"node "C:\p\app\node_modules\next\dist\bin\next" dev"#), "next dev");
        assert_eq!(label("node", r#"node C:\nodejs\node_modules\npm\bin\npm-cli.js run dev"#), "npm run dev");
        assert_eq!(label("node", r#"node C:\p\node_modules\@nestjs\cli\bin\nest.js start --watch"#), "nest start");
        assert_eq!(label("node", "node server.js"), "server");
        assert_eq!(label("node", "node"), "node");
        assert_eq!(
            label("node", r#""node" "C:\cache\_npx\6583\node_modules\.bin\\..\@modelcontextprotocol\server-pdf\dist\index.js" --stdio"#),
            "server-pdf"
        );
        assert_eq!(label("node", r#"node C:\fnm\node_modules\npm\bin\npx-cli.js -y @wonderwhy-er/desktop-commander@latest"#), "desktop-commander");
        assert_eq!(label("node", r#"node C:\p\api\dist\main.js"#), "api");
        assert_eq!(label("npm", "npm exec @wonderwhy-er/desktop-commander@latest"), "desktop-commander");
        assert_eq!(label("npm", "npm run dev"), "npm run dev");
        assert_eq!(label("node", "node -e const f=require('fs')"), "node -e");
        assert_eq!(label("pnpm", "pnpm dev"), "pnpm dev");
        assert_eq!(label("python", "python -m http.server 8000"), "http.server");
        assert_eq!(label("python3", "python3 manage.py runserver"), "manage.py runserver");
        assert_eq!(label("java", "java -jar build/libs/app-0.1.jar"), "app-0.1.jar");
        assert_eq!(label("java", "java -cp a.jar:b.jar com.empresa.Application --x"), "Application");
        assert_eq!(label("java", "java -Dorg.gradle.appname=gradlew -cp gradle-wrapper.jar org.gradle.wrapper.GradleWrapperMain bootRun"), "gradle");
        assert_eq!(label("dotnet", "dotnet run"), "dotnet run");
        assert_eq!(label("postgres", "postgres -D data"), "postgres");
    }

    fn proc(pid: u32, ppid: u32, exe: &str, cwd: &str, cmd: &str) -> Proc {
        Proc { pid, ppid, exe: exe.into(), cwd: cwd.into(), cmdline: cmd.into(), ..Default::default() }
    }

    #[test]
    fn arvore_e_projeto() {
        let mut t = Table::default();
        for p in [
            proc(10, 1, "windowsterminal", "", ""),
            proc(20, 10, "pwsh", r"C:\p\app", "pwsh"),
            proc(30, 20, "node", r"C:\p\app", r"node C:\nodejs\node_modules\npm\bin\npm-cli.js run dev"),
            proc(40, 30, "cmd", r"C:\p\app", "cmd /c vite"),
            proc(50, 40, "node", r"C:\p\app", r"node C:\p\app\node_modules\vite\bin\vite.js"),
            proc(60, 1, "code", "", "code"),
            proc(70, 60, "node", r"C:\p\app", r"node tsserver.js"),
            proc(80, 20, "python", r"C:\outro", "python -m http.server"),
        ] {
            t.procs.insert(p.pid, p);
        }
        t.listeners.push(Listener { port: 5173, addr: "127.0.0.1".into(), pid: 50 });
        t.listeners.push(Listener { port: 8000, addr: "0.0.0.0".into(), pid: 80 });
        // A raiz atravessa o `cmd /c` criado pelo npm e para no pwsh do terminal.
        assert_eq!(t.root_of(50), 30);
        assert_eq!(t.root_of(30), 30);
        assert_eq!(t.tree(30), vec![50, 40, 30]);
        let proj = Location::Windows(r"C:\p\app".into());
        let s = services(&t, &Host::Windows, Some(&proj));
        let labels: Vec<&str> = s.iter().map(|s| s.label.as_str()).collect();
        // Só o vite (o npm é a raiz dele); nem o tsserver do editor nem o python de fora.
        assert_eq!(labels, ["vite"]);
        assert_eq!(s[0].root, 30);
        assert_eq!(s[0].ports, vec![5173]);
        let all = services(&t, &Host::Windows, None);
        assert_eq!(all.iter().filter(|s| !s.ports.is_empty()).count(), 2);
        assert!(mentions(r#"node "C:\P\App\x.js""#, r"C:\p\app", '\\', true));
        assert!(!mentions(r"node C:\p\app2\x.js", r"C:\p\app", '\\', true));
    }

    #[test]
    fn saida_do_wsl() {
        let out = "LISTEN 0      511          0.0.0.0:5173      0.0.0.0:*    users:((\"node\",pid=1234,fd=23))\nLISTEN 0 4096 [::]:3000 [::]:* users:((\"node\",pid=1300,fd=20),(\"node\",pid=1301,fd=20))\n@@PS\n 1200  1100 -bash\n 1234  1200 node /home/me/app/node_modules/.bin/vite\n 1300  1200 /usr/bin/node dist/main.js\n 1400  1200 npm exec @wonderwhy-er/desktop-commander@latest\n@@CWD\nlrwxrwxrwx 1 me me 0 Dec 19 10:00 /proc/1234/cwd -> /home/me/app\nlrwxrwxrwx 1 me me 0 Dec 19 10:00 /proc/1300/cwd -> /home/me/api\n";
        let t = parse_wsl(out);
        assert_eq!(t.procs.len(), 4);
        assert_eq!(t.procs[&1234].cwd, "/home/me/app");
        assert_eq!((t.procs[&1200].exe.as_str(), t.procs[&1300].exe.as_str()), ("bash", "node"));
        assert_eq!(label(&t.procs[&1400].exe, &t.procs[&1400].cmdline), "desktop-commander");
        assert_eq!(t.listeners.len(), 3);
        assert_eq!(t.listeners[0], Listener { port: 5173, addr: "0.0.0.0".into(), pid: 1234 });
        let host = Host::Wsl("Ubuntu".into());
        let proj = Location::Wsl { distro: "Ubuntu".into(), path: "/home/me/app".into() };
        let s = services(&t, &host, Some(&proj));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].ports, vec![5173]);
        assert_eq!(Host::parse(&host.code()), Some(host));
    }
}
