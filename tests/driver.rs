//! Examples of calling read_xlsx through the SDK driver.

use dbdcx_driver::{Argument, Call, Extension, ExternalSourceFile, Host, Kind, Result};

use super::{doubles, one_output, texts, workbooks};

struct Orders;

impl Host for Orders {
    fn sources(&self, name: &str) -> Result<Vec<ExternalSourceFile>> {
        assert_eq!(name, "orders");
        Ok(vec![ExternalSourceFile::sequential("orders.xlsx", workbooks::orders())])
    }
}

fn extension() -> Result<Extension> {
    let path = std::env::var_os("XLSX_WASM").expect("XLSX_WASM is set by bazel test");
    Extension::load(&std::fs::read(path).unwrap())
}

fn read_xlsx(arguments: &[&str]) -> Call {
    let mut call = Call::new(Kind::Table, "read_xlsx");
    call.arguments.push(Argument::Sources("orders".into()));
    call.arguments
        .extend(arguments.iter().map(|s| Argument::Text((*s).into())));
    call
}

#[test]
fn a_range_includes_the_saved_formula_result() -> Result<()> {
    let call = read_xlsx(&["Report 2024", "B3:D6", "true"]);
    let output = extension()?.run(&call, &Orders)?;
    assert_eq!(output.run.description.columns, ["region", "2023", "2024"]);
    let batch = one_output(&output.run);
    assert_eq!(texts(&batch, 0), [Some("north"), Some("south"), Some("total")]);
    assert_eq!(doubles(&batch, 1), [Some(30.0), Some(40.0), Some(70.0)]);
    assert_eq!(doubles(&batch, 2), [Some(60.0), Some(80.0), None]);
    Ok(())
}

#[test]
fn a_text_only_range_can_keep_its_first_row() -> Result<()> {
    let call = read_xlsx(&["Orders", "B2:B5", "false"]);
    let output = extension()?.run(&call, &Orders)?;
    assert_eq!(output.run.description.columns, ["B"]);
    assert_eq!(
        texts(&one_output(&output.run), 0),
        [Some("Zoë"), Some("Ann & Bob"), Some("Eve")]
    );
    Ok(())
}

#[test]
fn retry_with_the_default_sheet_after_a_planning_error() -> Result<()> {
    let extension = extension()?;
    let error = extension.run(&read_xlsx(&["Missing"]), &Orders).unwrap_err();
    assert!(
        error.0.contains("orders.xlsx") && error.0.contains("no sheet 'Missing'"),
        "{error}"
    );

    let output = extension.run(&read_xlsx(&[]), &Orders)?;
    assert_eq!(output.run.description.columns, ["id", "customer", "price"]);
    assert_eq!(doubles(&one_output(&output.run), 2), [Some(9.99), Some(0.5), None]);
    Ok(())
}
