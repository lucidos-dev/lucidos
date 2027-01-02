use crate::Fallible;
use lucidos_engine::llm::ProviderKind;

const MODEL_PROVIDER_VAR: &str = "LUCIDOS_EVAL_MODEL_PROVIDER";

pub(crate) fn model_provider() -> Fallible<ProviderKind> {
    model_provider_pin(std::env::var(MODEL_PROVIDER_VAR))
}

fn model_provider_pin(raw: Result<String, std::env::VarError>) -> Fallible<ProviderKind> {
    match raw {
        Ok(name) => ProviderKind::from_name(&name).ok_or_else(|| {
            format!(
                "{MODEL_PROVIDER_VAR}: {}",
                lucidos_engine::llm::model_registry::unknown_provider_message(&name)
            )
            .into()
        }),
        Err(std::env::VarError::NotPresent) => Ok(ProviderKind::Vertex),
        Err(error) => Err(format!("{MODEL_PROVIDER_VAR}: {error}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unset_eval_model_provider_defaults_to_vertex() {
        assert_eq!(
            model_provider_pin(Err(std::env::VarError::NotPresent)).unwrap(),
            ProviderKind::Vertex
        );
        assert_eq!(
            model_provider_pin(Ok(ProviderKind::OpenAi.as_str().into())).unwrap(),
            ProviderKind::OpenAi
        );
        for name in ["", "   ", "Vertex", "retired-provider"] {
            let error = model_provider_pin(Ok(name.into())).unwrap_err().to_string();
            assert!(error.contains(MODEL_PROVIDER_VAR));
            assert!(error.contains("Unknown provider"));
        }
        assert!(model_provider_pin(Err(std::env::VarError::NotUnicode("invalid".into()))).is_err());
    }
}
