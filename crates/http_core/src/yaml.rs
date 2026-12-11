//! YAML text to a [`serde_json::Value`], so the OpenAPI and Insomnia v5 importers read JSON and
//! YAML through the same code. Uses `yaml-rust2` (already in the workspace for the viewer).

use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// Parses the first YAML document of `text`.
pub fn yaml_to_json(text: &str) -> Result<Value, String> {
    let docs =
        YamlLoader::load_from_str(text).map_err(|error| format!("YAML no válido: {error}"))?;
    docs.first()
        .map(convert)
        .ok_or_else(|| "El YAML está vacío.".to_string())
}

fn convert(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Real(text) => text
            .parse::<f64>()
            .ok()
            .and_then(Number::from_f64)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(text.clone())),
        Yaml::Integer(n) => Value::Number((*n).into()),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Array(items) => Value::Array(items.iter().map(convert).collect()),
        Yaml::Hash(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let key = match key {
                    Yaml::String(text) | Yaml::Real(text) => text.clone(),
                    Yaml::Integer(n) => n.to_string(),
                    Yaml::Boolean(b) => b.to_string(),
                    _ => continue,
                };
                out.insert(key, convert(value));
            }
            Value::Object(out)
        }
        Yaml::Null | Yaml::BadValue | Yaml::Alias(_) => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_lists_and_maps_convert() {
        let value = yaml_to_json(
            "a: 1\nb: 2.5\nc: yes_text\nd: true\ne: [1, two]\nf:\n  g: ~\n'200': ok\n",
        )
        .unwrap();
        assert_eq!(value["a"], 1);
        assert_eq!(value["b"], 2.5);
        assert_eq!(value["c"], "yes_text");
        assert_eq!(value["d"], true);
        assert_eq!(value["e"][1], "two");
        assert!(value["f"]["g"].is_null());
        assert_eq!(value["200"], "ok");
    }

    #[test]
    fn broken_yaml_is_an_error() {
        assert!(yaml_to_json("a: [1, 2").is_err());
        assert!(yaml_to_json("").is_err());
    }
}
