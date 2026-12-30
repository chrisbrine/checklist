use super::*;
impl Mock {
    pub(super) fn reference(&mut self, h: hyper::HeaderMap, v: &Value) -> Result<Value> {
        let mut receipt = self.write(h, v, "attachment_reference_save")?;
        let file = &v["file"];
        ensure!(
            v["machine_proof"]["signature"].is_string() && v.get("target_path").is_none(),
            "unverified reference"
        );
        receipt["data"] = json!({"id":v["attachment_id"].as_str().unwrap_or("file-one"),
            "revision":v["expected_revision"].as_u64().unwrap_or_default()+1,"task_id":v["task_id"],
            "project_id":PROJECT,"mode":"external_reference","local_ref":file["local_ref"],"name":file["name"],
            "workspace_revision":v["workspace_revision"],"machine_id":v["machine_proof"]["machine_id"],
            "root_ref":Uuid::from_u128(1),"kind":file["kind"],"size":file["size"],"sha256":file["sha256"]});
        Ok(receipt)
    }
}
