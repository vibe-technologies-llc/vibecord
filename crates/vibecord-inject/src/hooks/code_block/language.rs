use std::cmp::Reverse;

const MIN_SCORE: u32 = 4;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Contains(&'static str),
    ContainsAnyCase(&'static str),
    LineStarts(&'static str),
    Line(&'static str),
    LineEnds(&'static str),
    StartsWith(&'static str),
    Json,
}

#[derive(Clone, Copy, Debug)]
struct Sign {
    kind: Kind,
    weight: u32,
}

struct Language {
    tag: &'static str,
    signs: &'static [Sign],
    refines: Option<&'static str>,
}

const fn contains(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::Contains(text),
        weight,
    }
}

const fn any_case(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::ContainsAnyCase(text),
        weight,
    }
}

const fn line_starts(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::LineStarts(text),
        weight,
    }
}

const fn line(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::Line(text),
        weight,
    }
}

const fn line_ends(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::LineEnds(text),
        weight,
    }
}

const fn starts_with(text: &'static str, weight: u32) -> Sign {
    Sign {
        kind: Kind::StartsWith(text),
        weight,
    }
}

const JSON: Sign = Sign {
    kind: Kind::Json,
    weight: 12,
};

const LANGUAGES: &[Language] = &[
    Language {
        tag: "json",
        signs: &[JSON],
        refines: None,
    },
    Language {
        tag: "rust",
        signs: &[
            contains("fn main()", 4),
            line_starts("fn ", 3),
            line_starts("pub fn ", 4),
            line_starts("pub(crate) ", 4),
            line_starts("impl ", 3),
            line_starts("impl<", 4),
            line_starts("use std::", 5),
            line_starts("mod ", 2),
            contains("let mut ", 3),
            contains("println!(", 4),
            contains("format!(", 3),
            contains("vec![", 4),
            contains("#[derive(", 5),
            contains("#[cfg(", 4),
            contains("&self", 3),
            contains("&mut ", 2),
            contains("crate::", 3),
            contains(".unwrap()", 3),
            contains("Option<", 2),
            contains("Result<", 2),
            contains("-> Self", 3),
            contains("::new(", 1),
            contains("match ", 1),
        ],
        refines: None,
    },
    Language {
        tag: "python",
        signs: &[
            line_starts("def ", 3),
            line_starts("from ", 1),
            line_starts("import ", 1),
            line_starts("elif ", 4),
            line_starts("class ", 1),
            line_starts("@", 1),
            contains("__init__", 4),
            contains("__name__", 4),
            contains("self.", 1),
            contains("print(", 1),
            contains(" is None", 3),
            contains(" not in ", 3),
            contains("lambda ", 2),
            contains("True", 1),
            contains("False", 1),
            line_ends(":", 1),
        ],
        refines: None,
    },
    Language {
        tag: "javascript",
        signs: &[
            line_starts("const ", 2),
            line_starts("let ", 1),
            line_starts("var ", 1),
            line_starts("function ", 3),
            line_starts("export ", 2),
            contains("console.log(", 5),
            contains("require(", 3),
            contains("document.", 3),
            contains("=> ", 2),
            contains("===", 3),
            contains("!==", 3),
            contains("undefined", 2),
            contains("async ", 1),
            contains("await ", 1),
            contains("module.exports", 5),
        ],
        refines: None,
    },
    Language {
        tag: "typescript",
        signs: &[
            contains(": string", 4),
            contains(": number", 4),
            contains(": boolean", 4),
            contains(": void", 3),
            contains(": any", 3),
            line_starts("interface ", 3),
            line_starts("export interface ", 5),
            line_starts("type ", 2),
            contains(" as const", 4),
        ],
        refines: Some("javascript"),
    },
    Language {
        tag: "c",
        signs: &[
            line_starts("#include ", 5),
            line_starts("#define ", 4),
            contains("int main(", 4),
            contains("printf(", 3),
            contains("malloc(", 3),
            contains("free(", 1),
            contains("sizeof(", 2),
            contains("NULL", 2),
            contains("char *", 2),
            contains("void ", 1),
            contains("->", 1),
        ],
        refines: None,
    },
    Language {
        tag: "cpp",
        signs: &[
            contains("std::", 4),
            contains("#include <iostream>", 5),
            contains("cout <<", 4),
            contains("template<", 4),
            contains("template <", 4),
            line_starts("namespace ", 3),
            contains("nullptr", 4),
            contains("::", 1),
        ],
        refines: Some("c"),
    },
    Language {
        tag: "java",
        signs: &[
            contains("public static void main", 6),
            contains("System.out.print", 6),
            line_starts("import java.", 6),
            line_starts("package ", 1),
            contains("public class ", 4),
            contains("@Override", 4),
            contains("String[]", 3),
            contains("private ", 1),
            contains("public ", 1),
            contains("new ", 1),
        ],
        refines: None,
    },
    Language {
        tag: "kotlin",
        signs: &[
            line_starts("fun ", 4),
            line_starts("val ", 3),
            line_starts("import kotlin", 6),
            contains("data class ", 5),
            contains("println(", 1),
            contains("when (", 2),
            contains("?.", 1),
            contains("!!", 1),
        ],
        refines: None,
    },
    Language {
        tag: "csharp",
        signs: &[
            line_starts("using System", 6),
            contains("Console.Write", 6),
            contains("{ get; set; }", 6),
            line_starts("namespace ", 2),
            contains("public void ", 2),
            contains("string ", 1),
            contains("var ", 1),
        ],
        refines: None,
    },
    Language {
        tag: "go",
        signs: &[
            line_starts("package ", 3),
            line_starts("func ", 4),
            line_starts("import (", 4),
            contains("fmt.", 4),
            contains(":= ", 3),
            contains("err != nil", 5),
            contains("go func", 3),
            contains("chan ", 2),
        ],
        refines: None,
    },
    Language {
        tag: "bash",
        signs: &[
            starts_with("#!/bin/", 8),
            starts_with("#!/usr/bin/env bash", 8),
            line_starts("sudo ", 3),
            line_starts("echo ", 2),
            line_starts("export ", 1),
            line_starts("git ", 3),
            line_starts("cd ", 2),
            line_starts("$ ", 2),
            line_starts("apt ", 3),
            line_starts("pacman ", 3),
            line_starts("npm ", 2),
            line_starts("cargo ", 2),
            line("fi", 3),
            line("done", 2),
            line_ends("; then", 4),
            line_ends("; do", 4),
            contains("${", 2),
            contains("| grep", 3),
            contains(" && ", 1),
            contains(" > /dev/null", 4),
        ],
        refines: None,
    },
    Language {
        tag: "html",
        signs: &[
            starts_with("<!DOCTYPE html", 8),
            starts_with("<", 1),
            contains("<html", 5),
            contains("<div", 3),
            contains("</div>", 3),
            contains("<span", 2),
            contains("<a href", 3),
            contains("<script", 3),
            contains("class=\"", 2),
        ],
        refines: None,
    },
    Language {
        tag: "xml",
        signs: &[starts_with("<?xml", 10)],
        refines: None,
    },
    Language {
        tag: "css",
        signs: &[
            contains("px;", 3),
            contains("color:", 2),
            contains("margin:", 3),
            contains("padding:", 3),
            contains("display:", 3),
            contains("font-", 2),
            contains("@media", 4),
            contains("!important", 3),
            line_ends("{", 1),
            line("}", 1),
        ],
        refines: None,
    },
    Language {
        tag: "sql",
        signs: &[
            any_case("select ", 2),
            any_case(" from ", 2),
            any_case("where ", 1),
            any_case("insert into ", 5),
            any_case("create table ", 6),
            any_case("group by ", 4),
            any_case("order by ", 3),
            any_case("left join ", 4),
            any_case("inner join ", 4),
            any_case("delete from ", 5),
        ],
        refines: None,
    },
    Language {
        tag: "toml",
        signs: &[
            line_starts("[package]", 6),
            line_starts("[dependencies]", 6),
            line_starts("[workspace]", 6),
            line_starts("[[", 3),
            contains(" = \"", 2),
            contains(" = [", 1),
            contains(" = {", 2),
        ],
        refines: None,
    },
    Language {
        tag: "yaml",
        signs: &[
            starts_with("---\n", 3),
            line_starts("apiVersion:", 6),
            line_starts("- name: ", 4),
            line_starts("services:", 4),
            line_starts("steps:", 4),
            line_starts("on:", 2),
            line_starts("jobs:", 4),
        ],
        refines: None,
    },
    Language {
        tag: "lua",
        signs: &[
            line_starts("local ", 3),
            line_starts("elseif ", 3),
            line_starts("local function ", 5),
            contains(" ~= ", 4),
            contains("nil", 1),
            line("end", 2),
            line_ends(" then", 2),
        ],
        refines: None,
    },
    Language {
        tag: "ruby",
        signs: &[
            line_starts("def ", 2),
            line_starts("puts ", 3),
            line_starts("require '", 3),
            line_starts("attr_accessor ", 6),
            contains(".each do", 5),
            contains(" do |", 4),
            line("end", 2),
        ],
        refines: None,
    },
    Language {
        tag: "php",
        signs: &[
            starts_with("<?php", 12),
            contains("$this->", 6),
            contains("function ", 1),
            contains("echo ", 1),
        ],
        refines: None,
    },
    Language {
        tag: "diff",
        signs: &[
            line_starts("--- a/", 5),
            line_starts("+++ b/", 5),
            line_starts("@@ ", 5),
            line_starts("diff --git ", 8),
        ],
        refines: None,
    },
];

fn is_json(text: &str) -> bool {
    let text = text.trim();

    let bracketed = (text.starts_with('{') && text.ends_with('}'))
        || (text.starts_with('[') && text.ends_with(']'));

    bracketed && text.len() > 2 && serde_json::from_str::<serde_json::Value>(text).is_ok()
}

fn shows(sign: &Sign, text: &str, lowercase: &str) -> bool {
    let mut lines = text.lines();

    match sign.kind {
        Kind::Contains(needle) => text.contains(needle),
        Kind::ContainsAnyCase(needle) => lowercase.contains(needle),
        Kind::LineStarts(prefix) => lines.any(|line| line.trim_start().starts_with(prefix)),
        Kind::Line(whole) => lines.any(|line| line.trim() == whole),
        Kind::LineEnds(suffix) => lines.any(|line| line.trim_end().ends_with(suffix)),
        Kind::StartsWith(prefix) => text.trim_start().starts_with(prefix),
        Kind::Json => is_json(text),
    }
}

fn own_score(language: &Language, text: &str, lowercase: &str) -> u32 {
    language
        .signs
        .iter()
        .filter(|sign| shows(sign, text, lowercase))
        .map(|sign| sign.weight)
        .sum()
}

fn scores(text: &str) -> Vec<(&'static str, u32)> {
    let lowercase = text.to_lowercase();

    let own: Vec<u32> = LANGUAGES
        .iter()
        .map(|language| own_score(language, text, &lowercase))
        .collect();

    let score_of = |tag: &str| {
        LANGUAGES
            .iter()
            .position(|language| language.tag == tag)
            .map_or(0, |index| own[index])
    };

    LANGUAGES
        .iter()
        .zip(&own)
        .map(|(language, &score)| match language.refines {
            Some(base) if score > 0 => (language.tag, score + score_of(base)),
            Some(_) => (language.tag, 0),
            None => (language.tag, score),
        })
        .collect()
}

pub fn detect(text: &str) -> Option<&'static str> {
    let mut ranked = scores(text);

    ranked.sort_by_key(|&(_, score)| Reverse(score));

    match ranked[..] {
        [(tag, best), (_, second), ..] if best >= MIN_SCORE && best > second => Some(tag),
        [(tag, best)] if best >= MIN_SCORE => Some(tag),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_common_languages() {
        let samples = [
            (
                "fn main() {\n    let mut x = vec![1];\n    println!(\"{x:?}\");\n}",
                "rust",
            ),
            (
                "def greet(name):\n    if name is None:\n        return\n    print(name)",
                "python",
            ),
            (
                "const x = require('fs');\nconsole.log(x === undefined);",
                "javascript",
            ),
            (
                "interface User {\n  name: string;\n  age: number;\n}\nconst u: User = load();",
                "typescript",
            ),
            (
                "#include <stdio.h>\nint main(void) {\n    printf(\"hi\");\n}",
                "c",
            ),
            (
                "#include <iostream>\nint main() {\n    std::cout << \"hi\";\n}",
                "cpp",
            ),
            (
                "public class Main {\n    public static void main(String[] args) {\n        System.out.println(\"hi\");\n    }\n}",
                "java",
            ),
            (
                "package main\n\nimport (\n\t\"fmt\"\n)\n\nfunc main() {\n\tfmt.Println(\"hi\")\n}",
                "go",
            ),
            ("#!/bin/bash\nif [ -f x ]; then\n  echo yes\nfi", "bash"),
            ("{\"name\": \"vibecord\", \"plugins\": [1, 2]}", "json"),
            (
                "SELECT id, name FROM users WHERE id = 1 ORDER BY name;",
                "sql",
            ),
            (
                "[package]\nname = \"vibecord\"\n\n[dependencies]\nserde = \"1.0.0\"",
                "toml",
            ),
            (".button {\n  color: red;\n  padding: 4px;\n}", "css"),
            (
                "<div class=\"box\">\n  <a href=\"/\">home</a>\n</div>",
                "html",
            ),
            (
                "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b",
                "diff",
            ),
        ];

        for (text, tag) in samples {
            assert_eq!(detect(text), Some(tag), "{text}");
        }
    }

    #[test]
    fn prose_and_short_fragments_get_no_language() {
        assert_eq!(detect("cargo test"), None);
        assert_eq!(detect("just some words about the weather"), None);
        assert_eq!(detect("x"), None);
        assert_eq!(detect(""), None);
    }

    #[test]
    fn a_bare_number_is_not_json() {
        assert_eq!(detect("42"), None);
        assert_eq!(detect("[]"), None);
    }
}
