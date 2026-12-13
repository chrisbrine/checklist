use super::{AuthError, Error, HeaderMap, Mutation, OwnerHeaders, Value, field, json};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use serde::{Serialize, de::DeserializeOwned};

pub(super) fn mutation<'a>(
    headers: &'a HeaderMap,
    signature: Option<&'a OwnerHeaders>,
) -> Result<Mutation<'a>, Error> {
    Ok(Mutation {
        command_id: field(headers, "checklist-command-id")?.ok_or(Error::AdmissionRequired)?,
        admission: field(headers, "checklist-command-admission")?,
        signature,
    })
}

pub(super) fn typed<T: DeserializeOwned>(body: Value) -> Result<T, Error> {
    serde_json::from_value(body).map_err(|_| Error::InvalidInput)
}

pub(super) fn empty(body: &Value) -> Result<(), Error> {
    if body.is_null() || body.as_object().is_some_and(|fields| fields.is_empty()) {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

pub(super) fn data(value: impl Serialize) -> Result<Value, AuthError> {
    let value = serde_json::to_value(value).map_err(|_| Error::Conflict)?;
    Ok(json!({"data":value}))
}

pub(super) fn receipt_json(
    receipt: Receipt,
    capability: Option<Value>,
) -> Result<Value, AuthError> {
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) = receipt.outcome
    else {
        return Err(Error::receipt_unavailable(&receipt.command_id, Error::Conflict).into());
    };
    Ok(
        json!({"data":capability.unwrap_or(value),"command_id":receipt.command_id,"command_outcome":"succeeded"}),
    )
}
