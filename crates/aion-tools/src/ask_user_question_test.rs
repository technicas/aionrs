use super::*;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn valid_input() -> Value {
        json!({
            "questions": [
                {
                    "question": "Which database should we use?",
                    "header": "Database",
                    "multiSelect": false,
                    "options": [
                        {"label": "PostgreSQL", "description": "Relational"},
                        {"label": "SQLite"}
                    ]
                },
                {
                    "question": "Which features do you want?",
                    "multiSelect": true,
                    "options": [
                        {"label": "Auth"},
                        {"label": "Billing"},
                        {"label": "Search"}
                    ]
                }
            ]
        })
    }

    // -- validation: happy paths -------------------------------------------

    #[test]
    fn validates_multiple_questions_and_normalizes_defaults() {
        let questions = validate_questions(&valid_input()).unwrap();
        assert_eq!(questions.len(), 2);

        assert_eq!(questions[0].question, "Which database should we use?");
        assert_eq!(questions[0].header.as_deref(), Some("Database"));
        assert!(!questions[0].multi_select);
        assert_eq!(questions[0].options.len(), 2);
        assert_eq!(questions[0].options[0].label, "PostgreSQL");
        assert_eq!(questions[0].options[0].description.as_deref(), Some("Relational"));
        assert_eq!(questions[0].options[1].description, None);

        assert_eq!(questions[1].header, None);
        assert!(questions[1].multi_select);
        assert_eq!(questions[1].options.len(), 3);
    }

    #[test]
    fn serializes_camel_case_and_omits_empty_optional_fields() {
        let questions = validate_questions(&json!({
            "questions": [{
                "question": "Free text?",
                "options": []
            }]
        }))
        .unwrap();
        let value = serde_json::to_value(&questions).unwrap();
        assert_eq!(value[0]["multiSelect"], false);
        assert_eq!(value[0]["options"], json!([]));
        assert!(value[0].get("header").is_none());
    }

    #[test]
    fn empty_or_missing_options_is_free_text_mode() {
        let missing = validate_questions(&json!({
            "questions": [{"question": "Your name?"}]
        }))
        .unwrap();
        assert!(missing[0].options.is_empty());
        assert!(!missing[0].multi_select);

        let empty = validate_questions(&json!({
            "questions": [{"question": "Your name?", "options": [], "multiSelect": true}]
        }))
        .unwrap();
        assert!(empty[0].options.is_empty());
        assert!(empty[0].multi_select);
    }

    #[test]
    fn null_header_and_multiselect_are_tolerated() {
        let questions = validate_questions(&json!({
            "questions": [{"question": "Q?", "header": null, "multiSelect": null, "options": null}]
        }))
        .unwrap();
        assert_eq!(questions[0].header, None);
        assert!(!questions[0].multi_select);
        assert!(questions[0].options.is_empty());
    }

    #[test]
    fn accepts_boundary_limits() {
        let question = "q".repeat(MAX_QUESTION_CHARS);
        let header = "h".repeat(MAX_HEADER_CHARS);
        let label = "l".repeat(MAX_LABEL_CHARS);
        let description = "d".repeat(MAX_DESCRIPTION_CHARS);
        let four_questions: Vec<Value> = (0..MAX_QUESTIONS)
            .map(|_| {
                json!({
                    "question": question,
                    "header": header,
                    "options": [
                        {"label": label, "description": description},
                        {"label": "second"}
                    ]
                })
            })
            .collect();
        let questions = validate_questions(&json!({ "questions": four_questions })).unwrap();
        assert_eq!(questions.len(), MAX_QUESTIONS);
        assert_eq!(questions[0].question.chars().count(), MAX_QUESTION_CHARS);
        assert_eq!(questions[0].options[0].label.chars().count(), MAX_LABEL_CHARS);
        assert_eq!(
            questions[0].options[0].description.as_deref().unwrap().chars().count(),
            MAX_DESCRIPTION_CHARS
        );
    }

    // -- validation: rejections --------------------------------------------

    #[test]
    fn rejects_missing_or_empty_or_too_many_questions() {
        assert!(validate_questions(&json!({})).unwrap_err().contains("questions"));
        assert!(validate_questions(&json!({ "questions": "nope" })).is_err());
        assert!(validate_questions(&json!({ "questions": [] })).is_err());
        let too_many: Vec<Value> = (0..=MAX_QUESTIONS)
            .map(|i| json!({"question": format!("q{i}")}))
            .collect();
        assert!(validate_questions(&json!({ "questions": too_many })).is_err());
        assert!(validate_questions(&json!("not an object")).is_err());
    }

    #[test]
    fn rejects_invalid_question_fields() {
        assert!(validate_questions(&json!({"questions": [{}]})).is_err());
        assert!(validate_questions(&json!({"questions": [{"question": 5}]})).is_err());
        assert!(validate_questions(&json!({"questions": [{"question": "   "}]})).is_err());
        let long_q = "x".repeat(MAX_QUESTION_CHARS + 1);
        assert!(validate_questions(&json!({"questions": [{"question": long_q}]})).is_err());
        assert!(validate_questions(&json!({"questions": [{"question": "q", "header": 1}]})).is_err());
        let long_header = "h".repeat(MAX_HEADER_CHARS + 1);
        assert!(validate_questions(&json!({"questions": [{"question": "q", "header": long_header}]})).is_err());
        assert!(validate_questions(&json!({"questions": [{"question": "q", "multiSelect": "yes"}]})).is_err());
    }

    #[test]
    fn rejects_single_option_and_too_many_options() {
        let single = json!({
            "questions": [{"question": "q", "options": [{"label": "Only"}]}]
        });
        assert!(validate_questions(&single).unwrap_err().contains("2-6"));

        let seven: Vec<Value> = (0..7).map(|i| json!({"label": format!("L{i}")})).collect();
        let too_many = json!({"questions": [{"question": "q", "options": seven}]});
        assert!(validate_questions(&too_many).is_err());

        assert!(validate_questions(&json!({"questions": [{"question": "q", "options": "x"}]})).is_err());
    }

    #[test]
    fn rejects_invalid_options() {
        let bad_label = json!({
            "questions": [{"question": "q", "options": [{"label": "A"}, {"label": " "}]}]
        });
        assert!(validate_questions(&bad_label).is_err());

        let missing_label = json!({
            "questions": [{"question": "q", "options": [{"description": "x"}, {"label": "A"}]}]
        });
        assert!(validate_questions(&missing_label).is_err());

        let long_label = "l".repeat(MAX_LABEL_CHARS + 1);
        let label_too_long = json!({
            "questions": [{"question": "q", "options": [{"label": long_label}, {"label": "A"}]}]
        });
        assert!(validate_questions(&label_too_long).is_err());

        let long_desc = "d".repeat(MAX_DESCRIPTION_CHARS + 1);
        let description_too_long = json!({
            "questions": [{"question": "q", "options": [
                {"label": "A", "description": long_desc},
                {"label": "B"}
            ]}]
        });
        assert!(validate_questions(&description_too_long).is_err());

        let non_string_option = json!({
            "questions": [{"question": "q", "options": ["A", "B"]}]
        });
        assert!(validate_questions(&non_string_option).is_err());
    }

    #[test]
    fn rejects_duplicate_and_other_labels() {
        let duplicate = json!({
            "questions": [{"question": "q", "options": [{"label": "Alpha"}, {"label": "alpha"}]}]
        });
        let err = validate_questions(&duplicate).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");

        let other = json!({
            "questions": [{"question": "q", "options": [{"label": "Other"}, {"label": "Beta"}]}]
        });
        let err = validate_questions(&other).unwrap_err();
        assert!(err.contains("Other"), "{err}");
    }

    // -- tool metadata / fallback execution ---------------------------------

    #[test]
    fn tool_metadata_is_stable() {
        let tool = AskUserQuestionTool::new();
        assert_eq!(tool.name(), "AskUserQuestion");
        assert_eq!(tool.category(), ToolCategory::Info);
        assert!(!tool.is_deferred());
        assert!(!tool.is_concurrency_safe(&valid_input()));
        assert_eq!(tool.describe(&valid_input()), "AskUserQuestion: 2 question(s)");

        let schema = tool.input_schema();
        assert_eq!(schema["required"], json!(["questions"]));
        assert_eq!(schema["properties"]["questions"]["minItems"], 1);
        assert_eq!(schema["properties"]["questions"]["maxItems"], MAX_QUESTIONS);
        let item_schema = &schema["properties"]["questions"]["items"];
        assert_eq!(item_schema["required"], json!(["question"]));
        assert_eq!(
            item_schema["properties"]["options"]["items"]["required"],
            json!(["label"])
        );
    }

    #[tokio::test]
    async fn execute_rejects_invalid_input_and_reports_host_requirement_for_valid_input() {
        let tool = AskUserQuestionTool::new();

        let invalid = tool.execute(json!({ "questions": [] })).await;
        assert!(invalid.is_error);
        assert!(invalid.content.contains("Invalid AskUserQuestion input"));
        assert!(invalid.content.contains("at least 1 question"));

        let valid = tool.execute(valid_input()).await;
        assert!(valid.is_error);
        assert!(valid.content.contains("host engine"), "{}", valid.content);
    }
}
