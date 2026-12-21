//! Themed integration suite (#695): the small test files in one binary.
//! Each module is the original file, moved verbatim.

#[path = "suites/issue71_family/issue22_audit.rs"]
mod issue22_audit;
#[path = "suites/issue71_family/issue22_covering.rs"]
mod issue22_covering;
#[path = "suites/issue71_family/issue386_single_format.rs"]
mod issue386_single_format;
#[path = "suites/issue71_family/issue71b_dotted.rs"]
mod issue71b_dotted;
#[path = "suites/issue71_family/issue71c_elem_match.rs"]
mod issue71c_elem_match;
#[path = "suites/issue71_family/issue71c_pipeline.rs"]
mod issue71c_pipeline;
#[path = "suites/issue71_family/issue71d_explain_schema.rs"]
mod issue71d_explain_schema;
#[path = "suites/issue71_family/issue71f_projection.rs"]
mod issue71f_projection;

