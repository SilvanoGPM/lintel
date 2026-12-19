//! Techs do projeto pelos arquivos da raiz (package.json, Cargo.toml, go.mod…).

use std::collections::HashSet;
use std::path::Path;

use crate::icons::ICONS;

#[derive(Clone, Debug, PartialEq)]
pub struct Tech {
    pub id: &'static str,
    pub name: &'static str,
    pub color: &'static str,
    path: &'static str,
}

impl Tech {
    pub fn by_id(id: &str) -> Option<Tech> {
        ICONS.iter().find(|(i, ..)| *i == id).map(|&(id, name, color, path)| Tech { id, name, color, path })
    }

    /// Logo em SVG (24×24) na cor da marca, ou em `color`.
    pub fn svg(&self, color: Option<&str>) -> String {
        svg_path(self.path, color.unwrap_or(self.color))
    }
}

pub fn svg_path(path: &str, color: &str) -> String {
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path fill=\"{color}\" d=\"{path}\"/></svg>")
}

/// Ordem de exibição: frameworks, depois linguagens, depois ferramentas/runtimes.
const ORDER: &[&str] = &[
    "next", "nest", "nuxt", "astro", "angular", "svelte", "vue", "react", "spring", "laravel", "django", "flutter",
    "typescript", "rust", "go", "kotlin", "java", "python", "php", "ruby", "dotnet", "dart", "swift", "elixir", "cpp", "c",
    "zig", "node", "bun", "deno", "vite", "docker",
];

/// O que os arquivos da raiz dizem. `read` lê um arquivo da raiz (até alguns KB).
pub fn detect_from(names: &[String], read: &dyn Fn(&str) -> Option<String>) -> Vec<&'static str> {
    let has = |n: &str| names.iter().any(|f| f.eq_ignore_ascii_case(n));
    let ends = |suffix: &str| names.iter().any(|f| f.to_lowercase().ends_with(suffix));
    let mut found: HashSet<&'static str> = HashSet::new();

    if has("package.json") {
        let pkg = read("package.json").unwrap_or_default();
        let dep = |name: &str| pkg.contains(&format!("\"{name}\""));
        if has("bun.lockb") || has("bun.lock") {
            found.insert("bun");
        } else {
            found.insert("node");
        }
        if has("tsconfig.json") || dep("typescript") {
            found.insert("typescript");
        }
        for (d, t) in [
            ("next", "next"),
            ("@nestjs/core", "nest"),
            ("nuxt", "nuxt"),
            ("astro", "astro"),
            ("@angular/core", "angular"),
            ("svelte", "svelte"),
            ("vue", "vue"),
            ("react", "react"),
            ("vite", "vite"),
        ] {
            if dep(d) {
                found.insert(t);
            }
        }
        // Framework por cima já diz o resto.
        if found.contains("next") {
            found.remove("react");
        }
        if found.contains("nuxt") {
            found.remove("vue");
        }
    } else if has("tsconfig.json") {
        found.insert("typescript");
    }
    if has("deno.json") || has("deno.jsonc") {
        found.insert("deno");
        found.remove("node");
    }
    if has("cargo.toml") {
        found.insert("rust");
    }
    if has("go.mod") {
        found.insert("go");
    }
    if has("pom.xml") {
        found.insert("java");
        if read("pom.xml").is_some_and(|t| t.contains("spring-boot")) {
            found.insert("spring");
        }
    }
    let gradle = ["build.gradle.kts", "build.gradle", "settings.gradle.kts", "settings.gradle"];
    if let Some(file) = gradle.iter().find(|g| has(g)) {
        let text = read(file).unwrap_or_default();
        if file.ends_with(".kts") || text.contains("kotlin") {
            found.insert("kotlin");
        } else {
            found.insert("java");
        }
        if text.contains("org.springframework.boot") {
            found.insert("spring");
        }
        // Android/Flutter: o Gradle mora em android/; ali o pubspec manda.
    }
    if ["pyproject.toml", "requirements.txt", "setup.py", "pipfile", "uv.lock", "poetry.lock"].iter().any(|f| has(f)) {
        found.insert("python");
        let reqs = read("requirements.txt").unwrap_or_default() + &read("pyproject.toml").unwrap_or_default();
        if has("manage.py") || reqs.to_lowercase().contains("django") {
            found.insert("django");
        }
    }
    if has("composer.json") {
        found.insert("php");
        if has("artisan") {
            found.insert("laravel");
        }
    }
    if has("gemfile") {
        found.insert("ruby");
    }
    if ends(".csproj") || ends(".sln") || ends(".fsproj") || has("global.json") {
        found.insert("dotnet");
    }
    if has("pubspec.yaml") {
        found.insert("dart");
        if read("pubspec.yaml").is_some_and(|t| t.contains("flutter:")) {
            found.insert("flutter");
            found.remove("kotlin");
            found.remove("java");
        }
    }
    if has("package.swift") {
        found.insert("swift");
    }
    if has("mix.exs") {
        found.insert("elixir");
    }
    if has("cmakelists.txt") {
        found.insert("cpp");
    } else if has("makefile") && names.iter().any(|f| f.to_lowercase().ends_with(".c")) {
        found.insert("c");
    }
    if has("build.zig") {
        found.insert("zig");
    }
    if ["dockerfile", "docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"].iter().any(|f| has(f)) {
        found.insert("docker");
    }
    let mut out: Vec<&'static str> = ORDER.iter().copied().filter(|t| found.contains(t)).collect();
    // TypeScript num projeto Node: o "node" fica depois (TS já diz bastante).
    if out.contains(&"typescript") && out.contains(&"node") {
        out.retain(|t| *t != "node");
        out.push("node");
    }
    out
}

/// Techs de uma pasta (Windows ou UNC do WSL).
pub fn detect(root: &Path) -> Vec<Tech> {
    let names: Vec<String> = std::fs::read_dir(root)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    let read = |name: &str| -> Option<String> {
        let real = names.iter().find(|n| n.eq_ignore_ascii_case(name))?;
        let bytes = std::fs::read(root.join(real)).ok()?;
        Some(String::from_utf8_lossy(&bytes[..bytes.len().min(64 * 1024)]).into_owned())
    };
    detect_from(&names, &read).into_iter().filter_map(Tech::by_id).collect()
}

/// Marcadores de "isto é a raiz de um projeto" (para subir a partir de uma pasta do Explorer).
pub const MARKERS: &[&str] = &[
    "package.json", "cargo.toml", "go.mod", "pom.xml", "build.gradle", "build.gradle.kts", "settings.gradle",
    "settings.gradle.kts", "pyproject.toml", "requirements.txt", "composer.json", "gemfile", "pubspec.yaml",
    "package.swift", "mix.exs", "cmakelists.txt", "build.zig", "deno.json",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn run(files: &[(&str, &str)]) -> Vec<&'static str> {
        let names: Vec<String> = files.iter().map(|(n, _)| n.to_string()).collect();
        let read = |n: &str| files.iter().find(|(f, _)| f.eq_ignore_ascii_case(n)).map(|(_, c)| c.to_string());
        detect_from(&names, &read)
    }

    #[test]
    fn node_e_frameworks() {
        assert_eq!(
            run(&[("package.json", r#"{"dependencies":{"next":"15","react":"19"}}"#), ("tsconfig.json", "")]),
            ["next", "typescript", "node"]
        );
        assert_eq!(run(&[("package.json", r#"{"dependencies":{"@nestjs/core":"10"}}"#), ("tsconfig.json", "")]), ["nest", "typescript", "node"]);
        assert_eq!(run(&[("package.json", r#"{"devDependencies":{"vite":"5","react":"19"}}"#), ("bun.lockb", "")]), ["react", "bun", "vite"]);
        assert_eq!(run(&[("package.json", "{}")]), ["node"]);
    }

    #[test]
    fn outras_linguagens() {
        assert_eq!(run(&[("Cargo.toml", ""), ("Dockerfile", "")]), ["rust", "docker"]);
        assert_eq!(run(&[("go.mod", "")]), ["go"]);
        assert_eq!(run(&[("build.gradle.kts", ""), ("settings.gradle.kts", "")]), ["kotlin"]);
        assert_eq!(run(&[("pom.xml", "<artifactId>spring-boot-starter</artifactId>")]), ["spring", "java"]);
        assert_eq!(run(&[("requirements.txt", "Django==5"), ("manage.py", "")]), ["django", "python"]);
        assert_eq!(run(&[("pubspec.yaml", "dependencies:\n  flutter:\n    sdk: flutter")]), ["flutter", "dart"]);
        assert_eq!(run(&[("App.sln", ""), ("App.csproj", "")]), ["dotnet"]);
        assert!(run(&[("README.md", "")]).is_empty());
    }

    #[test]
    fn icones_existem() {
        for id in ORDER {
            assert!(Tech::by_id(id).is_some(), "{id}");
        }
    }
}
