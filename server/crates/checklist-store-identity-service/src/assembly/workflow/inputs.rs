use super::*;

impl Preparation {
    pub fn archives(&self) -> &review::Archives {
        &self.archives
    }

    pub fn with_archives(mut self, archives: review::Archives) -> Self {
        self.archives = archives;
        self
    }
    pub fn for_method(method: &'static str, project: &str, args: &Value) -> Self {
        Self {
            method,
            project: project.into(),
            args: args.clone(),
            archives: review::Archives::default(),
            resolution_rule: None,
            prepared: Mutex::new(None),
            files: Vec::new(),
        }
    }
    pub fn with_file_scopes(mut self, files: Vec<Option<VerifiedFiles>>) -> Self {
        self.files = files;
        self
    }

    pub fn files(&self) -> Option<&VerifiedFiles> {
        self.files.first().and_then(Option::as_ref)
    }

    pub fn batch_files(&self) -> Vec<Option<&VerifiedFiles>> {
        self.files.iter().map(Option::as_ref).collect()
    }
    pub fn with_resolution_rule(mut self, code: &'static str, details: Value) -> Self {
        self.resolution_rule = Some((code, details));
        self
    }
}
