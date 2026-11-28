//! Module-edge projection for the production Lua `SourcePlugin` hook.
//!
//! `module_imports` is the only production discovery path. It runs the same
//! pure analyzer as `lower_to_ir` over unchanged bytes and publishes edges only
//! after the whole unit is admitted. A refused unit returns its exact
//! diagnostic and no edge, so Core starts no module read for it.

use super::analysis::{AdmittedUnit, AnalysisError, ImportClauseProjection, admit_production};
use vm::{ImportClause, ModuleImport, NamedImport, ParseError, SourceError, SourcePathError};

/// Project the ordered module edges of one admitted unit.
pub(super) fn module_imports(source: &str) -> Result<Vec<ModuleImport>, SourcePathError> {
    let admitted = admit_production(source).map_err(|error| {
        SourcePathError::Source(SourceError::Parse(analysis_parse_error(error)))
    })?;
    Ok(project_edges(&admitted))
}

fn project_edges(admitted: &AdmittedUnit<'_>) -> Vec<ModuleImport> {
    admitted
        .projected()
        .iter()
        .map(|import| ModuleImport {
            spec: import.spec.clone(),
            clause: match &import.clause {
                ImportClauseProjection::Namespace(alias) => ImportClause::Namespace(alias.clone()),
                ImportClauseProjection::Named { imported, local } => {
                    ImportClause::Named(vec![NamedImport {
                        imported: imported.clone(),
                        local: local.clone(),
                    }])
                }
            },
            line: usize::try_from(import.physical_line).unwrap_or(usize::MAX),
        })
        .collect()
}

pub(super) fn analysis_parse_error(error: AnalysisError) -> ParseError {
    ParseError {
        line: usize::try_from(error.physical_line).unwrap_or(usize::MAX),
        message: error.message,
        span: Some(vm::Span::new(
            0,
            usize::try_from(error.span.start).unwrap_or(usize::MAX),
            usize::try_from(error.span.end).unwrap_or(usize::MAX),
        )),
        code: None,
    }
}
