//! The public model-operation types, declared in the ungated contract
//! module so the desktop contract export (built without inference plugins)
//! sees them.
pub use crate::contract::model_operations::*;

#[cfg(all(test, feature = "export-contract"))]
mod image_to_text_schema_tests {
    use super::super::{modality::ModalityRequest, projection};
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn image_to_text_actual_dto_schema_export() {
        // These are the actual DTO schemas. Cross-field admission, image-byte
        // validity and numeric policy still belong to the Rust validators.
        let schemas: [(&str, Value); 6] = [
            (
                "operation-request.schema.json",
                serde_json::to_value(schemars::schema_for!(OperationRequest)).unwrap(),
            ),
            (
                "modality-request.schema.json",
                serde_json::to_value(schemars::schema_for!(ModalityRequest)).unwrap(),
            ),
            (
                "capabilities-response.schema.json",
                serde_json::to_value(schemars::schema_for!(CapabilitiesResponse)).unwrap(),
            ),
            (
                "capability-descriptor.schema.json",
                serde_json::to_value(schemars::schema_for!(CapabilityDescriptor)).unwrap(),
            ),
            (
                "operation-response.schema.json",
                serde_json::to_value(schemars::schema_for!(OperationResponse)).unwrap(),
            ),
            (
                "error-response.schema.json",
                serde_json::to_value(schemars::schema_for!(ErrorResponse)).unwrap(),
            ),
        ];
        // Documented variants are emitted as `oneOf` entries instead of `enum`.
        let enum_values = |schema: Value| -> Vec<Value> {
            match schema["enum"].as_array() {
                Some(values) => values.clone(),
                None => schema["oneOf"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|variant| {
                        variant["enum"]
                            .as_array()
                            .cloned()
                            .unwrap_or_else(|| vec![variant["const"].clone()])
                    })
                    .collect(),
            }
        };
        let capabilities =
            enum_values(serde_json::to_value(schemars::schema_for!(Capability)).unwrap());
        assert_eq!(
            &capabilities,
            &vec![
                json!("chat_generation"),
                json!("text_generation"),
                json!("text_embedding"),
                json!("image_generation"),
                json!("image_to_text"),
                json!("audio_transcription"),
                json!("audio_classification"),
                json!("multimodal_embedding"),
                json!("decision"),
                json!("rerank"),
                json!("video_generation"),
                json!("mesh_generation"),
                json!("speech_generation"),
            ],
            "new capabilities are appended; consumers ignore ones they do not use"
        );
        let formats =
            enum_values(serde_json::to_value(schemars::schema_for!(InputFormat)).unwrap());
        for format in [
            "png_base64",
            "jpeg_base64",
            "messages_image",
            "messages_text",
            "messages_multimodal",
        ] {
            assert!(formats.contains(&json!(format)));
        }

        let named = json!({"contract_version":1,"request_id":"schema-vision","model":"selected-vision","capability":"image_to_text","input":{"kind":"image","encoding":"png","data_base64":"AA=="},"output":"text","options":{"kind":"text_generation"}});
        let valid_shape: OperationRequest = serde_json::from_value(named.clone()).unwrap();
        projection::validate_image_to_text_request(&valid_shape).unwrap();
        let mut malformed = named.clone();
        malformed["input"]["url"] = json!("https://unselected.example/image");
        assert!(serde_json::from_value::<OperationRequest>(malformed).is_err());
        for field in ["stream", "options"] {
            let mut bad = named.clone();
            if field == "stream" {
                bad["stream"] = json!(true);
            } else {
                bad["options"]["max_tokens"] = json!(0);
            }
            let parsed: OperationRequest = serde_json::from_value(bad).unwrap();
            assert_eq!(
                projection::validate_image_to_text_request(&parsed)
                    .map_err(|rejection| rejection.code),
                Err(ErrorCode::InvalidRequest)
            );
        }
        let facade = json!({"contract_version":1,"request_id":"schema-facade","model":"selected-vision","input":{"kind":"image","encoding":"jpeg","data_base64":"AA=="},"output":"text","semantic_task":"image_to_text"});
        serde_json::from_value::<ModalityRequest>(facade.clone())
            .unwrap()
            .validate()
            .unwrap();
        let mut bad_facade = facade;
        bad_facade["input"]["encoding"] = json!("webp");
        assert!(serde_json::from_value::<ModalityRequest>(bad_facade).is_err());

        if let Some(directory) = std::env::var_os("PUMAS_IMAGE_CONTRACT_EXPORT_DIR") {
            let directory = std::path::PathBuf::from(directory);
            assert!(
                directory.is_dir(),
                "schema export requires the provided existing directory"
            );
            for (filename, schema) in schemas {
                let mut bytes = serde_json::to_vec_pretty(&schema).unwrap();
                bytes.push(b'\n');
                std::fs::write(directory.join(filename), bytes).unwrap();
            }
        }
    }
}
