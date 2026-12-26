//! `\mathsf`, `\mathbf` and the like take a math family on their first use, and keep it. The live
//! engine meets them in another order than the full run and must still show the same fonts.
//! Skipped without lualatex or the class.

mod common;

use common::differing;

#[test]
fn alphabets_first_used_in_another_order() {
    // the live engine leaves the columns to the full run, which meets \mathbf there
    let main = "\\documentclass{article}\n\\usepackage{multicol}\n\\begin{document}\n\
                First $\\mathsf{A}$.\n\n\
                \\begin{multicols}{2}\nColumns $\\mathbf{A}$.\n\nMore $\\mathit{A}$.\n\\end{multicols}\n\n\
                Then $\\mathbf{B}$.\n\nThen $\\mathtt{C}$.\n\nThen $\\mathit{D}$.\n\n\
                All $\\mathsf{A}\\mathbf{B}\\mathtt{C}\\mathit{D}$.\n\n\\end{document}\n";
    let Some(units) = common::units(
        "math-alphabets",
        &[("main.tex", main)],
        &["article.cls", "multicol.sty"],
    ) else {
        return;
    };
    let live = units.iter().filter(|u| u.verdict.is_some()).count();
    assert!(live >= 5, "{units:?}");
    let differing = differing(&units);
    assert!(
        differing.is_empty(),
        "differ from the full run: {differing:?}"
    );
}
