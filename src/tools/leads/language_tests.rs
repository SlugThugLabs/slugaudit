//! `leads` over languages other than Rust: call-site mechanics count the
//! calls of every language with call extraction, and `covers` lists exactly
//! the languages each count read.
use super::tests::{activate, count_of, entry, full_rows, request, run, run_on};
use crate::tools::query::{QueryRequest, query};
use rmcp::handler::server::wrapper::Parameters;
use slugaudit_test_check::{Check, TestResult, ensure, ensure_eq};
use std::fs;
use std::path::Path;

fn register(
    manager: &crate::sync::SourceSyncManager,
    root: &Path,
    id: &str,
    language: &str,
    query: &str,
) -> TestResult {
    crate::tools::mechanic::mechanic(
        &Parameters(crate::tools::MechanicRequest {
            path: Some(root.to_string_lossy().into_owned()),
            action: Some(crate::tools::MechanicAction::Add),
            cursor: None,
            legacy_paging: crate::tools::LegacyPaging::default(),
            id: Some(id.to_owned()),
            language: Some(language.to_owned()),
            weight: Some(1),
            query: Some(query.to_owned()),
            note: Some(format!("test {id}")),
            limit: Some(0),
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .check("register mechanic")?;
    Ok(())
}

const PY_EXPECT_QUERY: &str = r#"((call function: (attribute) @c (#match? @c "\.expect$")))"#;

/// A Python file with one `expect` call (pexpect's idiom) on line 5, next
/// to decoys in a comment and a string that must not count, and three other
/// calls (`print`, `outer`, `inner`).
const PYTHON_FIXTURE: &str = "# decoy: child.expect(\"comment\")
def run(child, x):
    text = \"child.expect('string')\"
    print(x)
    child.expect(\"prompt\")
    outer(inner(x))
";

fn python_project() -> TestResult<tempfile::TempDir> {
    let project = tempfile::tempdir().check("project dir")?;
    activate(project.path())?;
    fs::write(project.path().join("app.py"), PYTHON_FIXTURE).check("write python source")?;
    Ok(project)
}

#[test]
fn leads_counts_python_calls_and_covers_lists_python() -> TestResult {
    let project = python_project()?;
    let manager = crate::sync::SourceSyncManager::default();
    register(
        &manager,
        project.path(),
        "py_expect",
        "python",
        PY_EXPECT_QUERY,
    )?;

    let response = run_on(&manager, request(project.path(), Some("py_expect")))?;

    let expect = entry(&response, "py_expect")?;
    ensure_eq(&expect.count, &1, "expect.count == 1")?;
    ensure_eq(&expect.covers, &["python"], "expect.covers == [\"python\"]")?;
    let rows = full_rows(&response)?;
    ensure_eq(&rows.len(), &1, "rows.len() == 1")?;
    ensure_eq(
        &rows.first().check("rows[0]")?.file,
        &"app.py",
        "rows[0].file == \"app.py\"",
    )?;
    ensure_eq(
        &rows.first().check("rows[0]")?.line,
        &5,
        "rows[0].line == 5",
    )?;
    ensure_eq(
        &rows.first().check("rows[0]")?.detail,
        &"child.expect",
        "rows[0].detail == \"child.expect\"",
    )?;
    Ok(())
}

#[test]
fn query_reads_every_python_call_as_call_evidence() -> TestResult {
    let project = python_project()?;
    let sql = "SELECT json_extract(e.payload, '$.callee_name') AS name, e.start_line AS line, \
               json_extract(e.payload, '$.language') AS language \
               FROM evidence e WHERE e.kind = 'Call' ORDER BY e.start_byte";

    let rows = query(
        &Parameters(QueryRequest {
            path: Some(project.path().to_string_lossy().into_owned()),
            sql: sql.to_owned(),
            cursor: None,
            legacy_paging: crate::tools::page::LegacyPaging::default(),
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        &crate::sync::SourceSyncManager::default(),
    )
    .check("query succeeds")?
    .0
    .rows;

    let calls: Vec<(String, i64, String)> = rows
        .iter()
        .map(|row| -> TestResult<(String, i64, String)> {
            Ok((
                row["name"].as_str().check("name")?.to_owned(),
                row["line"].as_i64().check("line")?,
                row["language"].as_str().check("language")?.to_owned(),
            ))
        })
        .collect::<TestResult<_>>()?;
    let python = |name: &str, line| (name.to_owned(), line, "python".to_owned());
    ensure_eq(
        &calls,
        &[
            python("print", 4),
            python("expect", 5),
            python("outer", 6),
            python("inner", 6),
        ],
        "calls == [ python(\"print\", 4), python(\"expect\", 5), python(\"outer\", 6), python(\"inner\", 6) ]",
    )?;
    Ok(())
}

#[test]
fn call_mechanics_cover_no_language_for_a_project_without_call_extraction() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    activate(project.path())?;
    fs::write(
        project.path().join("app.rb"),
        b"def a(x)\n  x.expect()\nend\n",
    )
    .check("write ruby source")?;

    let manager = crate::sync::SourceSyncManager::default();
    register(
        &manager,
        project.path(),
        "rust_expect",
        "rust",
        r#"((call_expression function: (field_expression field: (field_identifier) @m)) (#eq? @m "expect"))"#,
    )?;
    register(&manager, project.path(), "rb_calls", "ruby", "(call) @c")?;
    let response = run_on(&manager, request(project.path(), None))?;

    ensure_eq(
        &count_of(&response, "rust_expect")?,
        &0,
        "count_of(&response, \"rust_expect\")? == 0",
    )?;
    ensure(
        entry(&response, "rust_expect")?.covers.is_empty(),
        "entry(&response, \"rust_expect\")?.covers.is_empty()",
    )?;
    ensure_eq(
        &entry(&response, "rb_calls")?.covers,
        &["ruby"],
        "entry(&response, \"rb_calls\")?.covers == [\"ruby\"]",
    )?;
    Ok(())
}

#[test]
fn covers_follows_the_pattern_filter() -> TestResult {
    let project = python_project()?;
    fs::write(
        project.path().join("lib.rs"),
        b"pub fn a(x: Option<u8>) -> u8 { x.expect(\"nope\") }\n",
    )
    .check("write rust source")?;
    let manager = crate::sync::SourceSyncManager::default();
    register(
        &manager,
        project.path(),
        "py_expect",
        "python",
        PY_EXPECT_QUERY,
    )?;

    let everything = run_on(&manager, request(project.path(), None))?;
    let mut rust_only = request(project.path(), None);
    rust_only.pattern = Some("*.rs".to_owned());
    let rust_only = run_on(&manager, rust_only)?;

    ensure_eq(
        &entry(&everything, "py_expect")?.covers,
        &["python"],
        "entry(&everything, \"py_expect\")?.covers == [\"python\"]",
    )?;
    ensure(
        entry(&rust_only, "py_expect")?.covers.is_empty(),
        "entry(&rust_only, \"py_expect\")?.covers.is_empty()",
    )?;
    Ok(())
}

#[test]
fn leads_notices_the_untested_languages_the_counts_cover() -> TestResult {
    let project = python_project()?;
    fs::write(project.path().join("lib.rs"), "pub fn a() {}\n").check("write rust source")?;
    let manager = crate::sync::SourceSyncManager::default();
    register(
        &manager,
        project.path(),
        "py_expect",
        "python",
        PY_EXPECT_QUERY,
    )?;

    let response = run_on(&manager, request(project.path(), None))?;

    ensure_eq(
        &response.notices,
        &["python: uses an untested grammar. \
             Only Rust is tested; treat python results as best-effort."],
        "response.notices == [ \"python: uses an untested grammar. \\ Only Rust is tested; treat python results as best-effort.\" ]",
    )?;
    Ok(())
}

#[test]
fn leads_for_a_rust_only_project_has_no_notices() -> TestResult {
    let project = tempfile::tempdir().check("project dir")?;
    activate(project.path())?;
    fs::write(project.path().join("lib.rs"), "pub fn a() {}\n").check("write rust source")?;

    let response = run(request(project.path(), None))?;

    ensure(
        response.notices.is_empty(),
        format!("{:?}", response.notices),
    )?;
    Ok(())
}

fn dense_let_body(statement_count: usize) -> String {
    let mut source = String::from("pub fn dense() {\n");
    for _ in 0..statement_count {
        source.push_str("    let _ = 0;\n");
    }
    source.push_str("}\n");
    source
}

fn register_custom_mechanic(
    manager: &crate::sync::SourceSyncManager,
    path: &str,
    id: &str,
    language: &str,
    query: &str,
) -> TestResult {
    crate::tools::mechanic(
        &Parameters(crate::tools::MechanicRequest {
            path: Some(path.to_owned()),
            action: Some(crate::tools::MechanicAction::Add),
            cursor: None,
            legacy_paging: crate::tools::LegacyPaging::default(),
            id: Some(id.to_owned()),
            language: Some(language.to_owned()),
            weight: None,
            query: Some(query.to_owned()),
            note: Some("regression fixture".to_owned()),
            limit: None,
            page_bytes: None,
        }),
        &crate::progress::NoopProgressSink,
        manager,
    )
    .check("register custom mechanic")?;
    Ok(())
}

#[test]
fn early_query_match_limit_stop_marks_only_scanned_languages_in_custom_covers() -> TestResult {
    let project = python_project()?;
    fs::write(project.path().join("a_small.rs"), dense_let_body(2)).check("write small rust")?;
    let path = project.path().to_string_lossy().into_owned();
    let manager = crate::sync::SourceSyncManager::default();
    register_custom_mechanic(
        &manager,
        &path,
        "let_quads",
        "rust",
        "(block (let_declaration) @hit (let_declaration) @hit)",
    )?;
    register_custom_mechanic(
        &manager,
        &path,
        "py_eval",
        "python",
        r#"(call function: (identifier) @callee (#eq? @callee "eval"))"#,
    )?;
    fs::write(project.path().join("b_dense.rs"), dense_let_body(370)).check("write dense rust")?;

    let response = run_on(&manager, request(project.path(), None))?;

    ensure_eq(
        &response.page.completeness,
        &Some(crate::tools::Completeness::Partial {
            limited_by: crate::tools::PageLimit::QueryMatchLimit,
            resume_after_file: None,
            files_scanned: 1,
            files_total: 3,
        }),
        "scan stops on QueryMatchLimit after scanning 1 rust file and 0 python files",
    )?;
    ensure_eq(
        &entry(&response, "let_quads")?.covers,
        &["rust"],
        "rust custom mechanic reports covers: [\"rust\"]",
    )?;
    ensure(
        entry(&response, "py_eval")?.covers.is_empty(),
        "unscanned python custom mechanic reports empty covers",
    )?;
    Ok(())
}
