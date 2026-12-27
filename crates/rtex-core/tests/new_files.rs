//! Files that the document names before they exist: once the project has one, the live engine
//! has to know what it brings, like the full run. Skipped without lualatex.

use rtex_core::session::CompileStatus;
use rtex_core::{Edit, Event, Session, SessionConfig};
use rtex_dl::Item;
use std::path::PathBuf;
use std::time::Duration;

const RED: &str = "1 0 0 rg";
const BLUE: &str = "0 0 1 rg";

struct Project {
    session: Session,
    root: PathBuf,
}

fn open(name: &str, main: &str) -> Option<Project> {
    if rtex_core::texlive::TexLive::discover().is_err() {
        eprintln!("SKIP: no lualatex");
        return None;
    }
    let root =
        rtex_core::proc::temp_dir().join(format!("rtex-new-{}-{name}", rtex_core::proc::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("project")).unwrap();
    std::fs::write(root.join("project/main.tex"), main).unwrap();
    let session = open_at(&root);
    Some(Project { session, root })
}

fn open_at(root: &std::path::Path) -> Session {
    let mut cfg = SessionConfig::new(root.join("project"), "main.tex");
    cfg.build_dir = root.join("build");
    cfg.debounce = Duration::from_millis(50);
    Session::open(cfg).unwrap()
}

impl Project {
    /// Like a host: the file on disk first, then its text. Says where the change went.
    fn write(&self, path: &str, text: &str) -> String {
        std::fs::write(self.root.join("project").join(path), text).unwrap();
        self.session.set_document(path, text).unwrap().routed
    }

    /// The end of the run for the present text.
    fn settle(&self) -> CompileStatus {
        let revision = self.session.versions().source_revision;
        let (event, _) = self.session.wait_for(Duration::from_secs(120), |e| {
            matches!(e, Event::LayoutUpdate { versions, convergence, .. }
                if versions.source_revision >= revision
                    && *convergence == rtex_core::Convergence::Converged)
        });
        match event.expect("a layout") {
            Event::LayoutUpdate { compile, .. } => compile,
            _ => unreachable!(),
        }
    }

    /// Replaces `old` in main.tex: the colours of the live answer.
    fn live(&self, old: &str, new: &str) -> Vec<String> {
        let at = self
            .session
            .document_text("main.tex")
            .unwrap()
            .find(old)
            .unwrap();
        let edit = Edit {
            start_byte: at,
            end_byte: at + old.len(),
            text: new.into(),
        };
        let result = self.session.apply_edit("main.tex", edit).unwrap();
        assert_eq!(result.routed, "fast", "{:?}", result.reasons);
        let (event, _) = self.session.wait_for(
            Duration::from_secs(60),
            |e| matches!(e, Event::ParagraphUpdate { edit_id, .. } if *edit_id == result.edit_id),
        );
        let Some(Event::ParagraphUpdate { status, dl, .. }) = event else {
            panic!("no live result")
        };
        assert_eq!(status, "ok");
        dl.lines
            .iter()
            .flat_map(|line| line.items.iter())
            .filter_map(|item| match item {
                Item::Color { data, .. } if !data.is_empty() => Some(data.clone()),
                _ => None,
            })
            .collect()
    }
}

fn has(colors: &[String], color: &str) -> bool {
    colors.iter().any(|c| c.contains(color))
}

#[test]
fn definitions_of_a_new_preamble_file_reach_the_live_engine() {
    let main = "\\documentclass{article}\n\\input{defs}\n\\begin{document}\nHello \\hi{world}.\n\n\
                Second paragraph.\n\\end{document}\n";
    let Some(p) = open("defs", main) else { return };
    let defs = |color: &str| {
        format!("\\usepackage{{xcolor}}\n\\newcommand{{\\hi}}[1]{{\\textcolor{{{color}}}{{#1}}}}\n")
    };
    assert_eq!(p.write("defs.tex", &defs("red")), "preamble");
    assert_eq!(p.settle(), CompileStatus::Ok);
    assert!(has(&p.live("world", "there"), RED));
    p.write("defs.tex", &defs("blue"));
    assert_eq!(p.settle(), CompileStatus::Ok);
    let colors = p.live("there", "again");
    assert!(has(&colors, BLUE) && !has(&colors, RED), "{colors:?}");

    // deleted, which takes a new session, and there again with other content
    std::fs::remove_file(p.root.join("project/defs.tex")).unwrap();
    let main = p.session.document_text("main.tex").unwrap();
    std::fs::write(p.root.join("project/main.tex"), main).unwrap();
    p.session.close();
    let p = Project {
        session: open_at(&p.root),
        root: p.root,
    };
    assert_eq!(p.write("defs.tex", &defs("red")), "preamble");
    assert_eq!(p.settle(), CompileStatus::Ok);
    let colors = p.live("again", "once more");
    assert!(has(&colors, RED) && !has(&colors, BLUE), "{colors:?}");
    p.session.close();
}

#[test]
fn a_new_file_that_the_preamble_asks_for_reaches_the_live_engine() {
    let main = "\\documentclass{article}\n\\usepackage{xcolor}\\definecolor{accent}{rgb}{1,0,0}\n\
                \\IfFileExists{opts.tex}{\\input{opts}}{}\n\\begin{document}\n\
                Hello \\textcolor{accent}{world}.\n\nSecond paragraph.\n\\end{document}\n";
    let Some(p) = open("opts", main) else { return };
    assert_eq!(p.settle(), CompileStatus::Ok);
    assert!(has(&p.live("world", "World"), RED));
    p.write("opts.tex", "\\definecolor{accent}{rgb}{0,0,1}\n");
    assert_eq!(p.settle(), CompileStatus::Ok);
    let colors = p.live("World", "there");
    assert!(has(&colors, BLUE) && !has(&colors, RED), "{colors:?}");
    p.session.close();
}

/// The preamble says how the text is divided into units: as if the file had always been there.
#[test]
fn environments_of_a_new_preamble_file_are_units() {
    let main =
        "\\documentclass{article}\n\\input{defs}\n\\begin{document}\n\\begin{claim}\nThe claim.\n\
                \\end{claim}\nText right after it.\n\\end{document}\n";
    let Some(p) = open("claim", main) else { return };
    let ranges = |s: &Session| -> Vec<_> {
        s.spans("main.tex")
            .iter()
            .map(|span| span.range.clone())
            .collect()
    };
    let before = ranges(&p.session);
    p.write("defs.tex", "\\newtheorem{claim}{Claim}\n");
    let late = ranges(&p.session);
    assert_eq!(p.settle(), CompileStatus::Ok);
    p.session.close();
    let fresh = open_at(&p.root);
    assert_ne!(before, late);
    assert_eq!(late, ranges(&fresh));
    fresh.close();
}

/// Colours that a file of the body defines, which comes late or which a new line names.
#[test]
fn definitions_of_a_new_body_file_reach_the_live_engine() {
    let main = "\\documentclass{article}\n\\usepackage{xcolor}\\definecolor{accent}{rgb}{1,0,0}\n\
                \\begin{document}\n\\input{setup}\n\nHello \\textcolor{accent}{world}.\n\n\
                The end.\n\\end{document}\n";
    let Some(p) = open("setup", main) else { return };
    p.write("setup.tex", "\\definecolor{accent}{rgb}{0,0,1}\n");
    assert_eq!(p.settle(), CompileStatus::Ok);
    let colors = p.live("world", "there");
    assert!(has(&colors, BLUE) && !has(&colors, RED), "{colors:?}");

    // tracked already, but nothing reads it before the edit
    p.write("other.tex", "\\definecolor{accent}{rgb}{0,1,0}\n");
    assert_eq!(p.settle(), CompileStatus::Ok);
    let text = p.session.document_text("main.tex").unwrap();
    p.write("main.tex", &text.replace("{setup}", "{other}"));
    assert_eq!(p.settle(), CompileStatus::Ok);
    let colors = p.live("there", "again");
    assert!(
        has(&colors, "0 1 0 rg") && !has(&colors, BLUE),
        "{colors:?}"
    );
    p.session.close();
}

/// The definitions of a file go with the line that reads it.
#[test]
fn definitions_of_a_file_that_is_not_read_any_more_leave_the_live_engine() {
    let main = "\\documentclass{article}\n\\usepackage{xcolor}\\definecolor{accent}{rgb}{1,0,0}\n\
                \\begin{document}\nHello \\textcolor{accent}{world}.\n\nThe end.\n\\end{document}\n";
    let Some(p) = open("undo", main) else { return };
    p.write("setup.tex", "\\definecolor{accent}{rgb}{0,0,1}\n");
    let with = |line: &str| main.replace("\nHello", &format!("\n{line}\n\nHello"));
    let check = |text: &str, color: &str, what: &str| {
        p.write("main.tex", text);
        assert_eq!(p.settle(), CompileStatus::Ok);
        let colors = p.live("world", "there");
        assert!(has(&colors, color), "{what}: {colors:?}");
        // back again, so that the next step changes nothing but the line
        p.live("there", "world");
    };
    check(&with("\\input{setup}"), BLUE, "added");
    check(main, RED, "undone");
    check(&with("\\input{setup}"), BLUE, "added again");
    check(&with("% \\input{setup}"), RED, "commented out");
    check(&with("\\input{setup}"), BLUE, "not a comment any more");
    check(&with("Other text."), RED, "replaced");
    p.session.close();
}

#[test]
fn an_edit_beside_an_input_keeps_the_live_engine() {
    let main =
        "\\documentclass{article}\n\\begin{document}\nSome text\n\\input{part}\nand more.\n\n\
                The end.\n\\end{document}\n";
    let Some(p) = open("beside", main) else {
        return;
    };
    p.write("part.tex", "of a part\n");
    assert_eq!(p.settle(), CompileStatus::Ok);
    let generation = p.session.versions().engine_generation;
    let routed = p.write("main.tex", &main.replace("Some text", "Some more text"));
    assert_ne!(routed, "preamble");
    assert_eq!(p.session.versions().engine_generation, generation);
    p.session.close();
}
