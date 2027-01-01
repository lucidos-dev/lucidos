use std::path::Path;

pub fn write_stub_executable(script: &Path, body: &str) {
    super::executable_file::write_executable(script, body.as_bytes()).expect("write the stub");
}
