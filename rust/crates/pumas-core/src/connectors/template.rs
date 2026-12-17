//! Rendering a connector's argv templates (ADR 0017 section 1).
//!
//! Templates are argument vectors, never shell text: each element is copied
//! with its `{variable}`s replaced, and the result is passed to the program
//! as argv. A variable without a value, or a list variable whose list is
//! empty, refuses the whole command with a reason.

use crate::plugins::connector::{template_variables, TemplateVariable};

/// The values a command may use. `None` means the command cannot name it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateValues {
    pub engine_url: Option<String>,
    pub config_path: Option<String>,
    pub server_url: Option<String>,
    pub invite_code: Option<String>,
    pub shared_models: Option<Vec<String>>,
    pub allowed_endpoints: Option<Vec<String>>,
    pub concurrency: Option<u32>,
    pub fd: Option<i32>,
}

impl TemplateValues {
    fn value(&self, variable: TemplateVariable) -> Result<String, String> {
        let missing = || {
            format!(
                "the template names {{{}}}, which this command has no value for",
                variable.name()
            )
        };
        let list = |values: &Option<Vec<String>>| match values {
            None => Err(missing()),
            // ct-agent reads an empty list as no restriction, so an empty
            // list is never substituted.
            Some(values) if values.is_empty() => Err(format!(
                "{{{}}} would be empty, and an empty list is never passed",
                variable.name()
            )),
            Some(values) => Ok(values.join(",")),
        };
        match variable {
            TemplateVariable::EngineUrl => self.engine_url.clone().ok_or_else(missing),
            TemplateVariable::ConfigPath => self.config_path.clone().ok_or_else(missing),
            TemplateVariable::ServerUrl => self.server_url.clone().ok_or_else(missing),
            TemplateVariable::InviteCode => self.invite_code.clone().ok_or_else(missing),
            TemplateVariable::SharedModels => list(&self.shared_models),
            TemplateVariable::AllowedEndpoints => list(&self.allowed_endpoints),
            TemplateVariable::Concurrency => self
                .concurrency
                .map(|value| value.to_string())
                .ok_or_else(missing),
            TemplateVariable::Fd => self.fd.map(|value| value.to_string()).ok_or_else(missing),
        }
    }
}

/// `template` with every variable replaced, or why it cannot be.
pub fn render(template: &[String], values: &TemplateValues) -> Result<Vec<String>, String> {
    template
        .iter()
        .map(|element| render_element(element, values))
        .collect()
}

fn render_element(element: &str, values: &TemplateValues) -> Result<String, String> {
    // Validates the element's braces and names first.
    let variables = template_variables(element)?;
    if variables.is_empty() {
        return Ok(element.to_owned());
    }
    let mut out = String::with_capacity(element.len());
    let mut rest = element;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or_else(|| format!("{element:?} has a '{{' with no matching '}}'"))?;
        let variable = TemplateVariable::parse(&after[..close])
            .ok_or_else(|| format!("{element:?} names an unknown variable"))?;
        out.push_str(&values.value(variable)?);
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn variables_are_replaced_per_element_and_lists_are_comma_separated() {
        let values = TemplateValues {
            engine_url: Some("http://127.0.0.1:9".into()),
            allowed_endpoints: Some(strings(&["chat", "images"])),
            fd: Some(4),
            ..Default::default()
        };
        assert_eq!(
            render(
                &strings(&[
                    "--engine",
                    "{engine_url}",
                    "--allow-endpoints",
                    "{allowed_endpoints}",
                    "x{fd}y"
                ]),
                &values
            )
            .unwrap(),
            strings(&[
                "--engine",
                "http://127.0.0.1:9",
                "--allow-endpoints",
                "chat,images",
                "x4y"
            ])
        );
    }

    #[test]
    fn a_missing_value_or_empty_list_refuses_with_a_reason() {
        let empty = TemplateValues {
            allowed_endpoints: Some(Vec::new()),
            ..Default::default()
        };
        let error = render(&strings(&["{allowed_endpoints}"]), &empty).unwrap_err();
        assert!(error.contains("never passed"), "{error}");
        let error = render(&strings(&["{invite_code}"]), &empty).unwrap_err();
        assert!(error.contains("no value"), "{error}");
    }

    #[test]
    fn a_value_is_never_split_or_interpreted() {
        let values = TemplateValues {
            invite_code: Some("a b; rm -rf /".into()),
            ..Default::default()
        };
        assert_eq!(
            render(&strings(&["{invite_code}"]), &values).unwrap(),
            strings(&["a b; rm -rf /"])
        );
    }
}
