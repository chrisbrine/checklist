use super::*;
use serde_json::{Value, json};

const SESSION: &str = "4f8b6c4e-0f5e-4b8e-9d55-2a4f0f6f1c11";

fn form(prompt: &str) -> Value {
    json!({"title":"Checklist orchestrator access","blocking":true,"file_requests":[],"questions":[
        {"id":"designation","type":"choice","prompt":prompt,
         "options":[{"id":"grant","label":"Grant"},{"id":"decline","label":"Decline"}]}]})
}

fn choose(ids: &[&str]) -> Value {
    json!({"complete":true,"answers":[{"question_id":"designation","option_ids":ids,"custom_text":""}]})
}

fn designation_form() -> Value {
    form(&designation_prompt(SESSION))
}

#[test]
fn grant_on_the_fixed_question_designates_the_named_session() {
    assert_eq!(
        designation_grant(&designation_form(), &choose(&["grant"]), SESSION),
        Ok(())
    );
    let explicit = json!({"title":"t","questions":[{"id":"designation","type":"choice",
        "prompt":designation_prompt(SESSION),"required":true,"multiple":false,"allow_custom":false,
        "options":[{"id":"grant","label":"Grant"},{"id":"decline","label":"Decline"}]}]});
    assert_eq!(
        designation_grant(&explicit, &choose(&["grant"]), SESSION),
        Ok(())
    );
}

#[test]
fn decline_or_no_choice_grants_nothing() {
    for response in [
        choose(&["decline"]),
        choose(&[]),
        choose(&["grant", "decline"]),
        json!({"answers":[]}),
        json!({"answers":[{"question_id":"designation","option_ids":["grant"],"custom_text":"no"}]}),
        json!({"answers":[{"question_id":"other","option_ids":["grant"],"custom_text":""}]}),
        json!({}),
    ] {
        assert_eq!(
            designation_grant(&designation_form(), &response, SESSION),
            Err(Refusal::NoGrantInAnswer),
            "{response}"
        );
    }
}

#[test]
fn the_question_names_this_session_and_no_other() {
    let other = form(&designation_prompt("9c5bd1a0-6d3c-4a3a-8a3e-1b0b1d2e3f40"));
    assert_eq!(
        designation_grant(&other, &choose(&["grant"]), SESSION),
        Err(Refusal::NotDesignationRequest)
    );
}

/// Review findings 9fcc8b49 and 546c4ce6: worker-written text cannot grant access,
/// whatever the owner picked or typed.
#[test]
fn worker_written_or_free_text_grants_refuse() {
    let label = json!({"title":"Policy example","questions":[{"id":"designation","type":"choice",
        "prompt":"Which example sentence should the policy document use?",
        "options":[{"id":"grant","label":"Grant"},{"id":"decline","label":"Decline"}]}]});
    let typed = json!({"title":"Access","questions":[{"id":"designation","prompt":designation_prompt(SESSION)}]});
    let typed_answer = json!({"answers":[{"question_id":"designation","text":"Yes, grant this session access to all projects."}]});
    let custom = {
        let mut form = designation_form();
        form["questions"][0]["allow_custom"] = json!(true);
        form
    };
    let custom_answer =
        json!({"answers":[{"question_id":"designation","option_ids":[],"custom_text":"Grant"}]});
    for (form, response) in [
        (label, choose(&["grant"])),
        (typed, typed_answer),
        (custom, custom_answer),
    ] {
        assert_eq!(
            designation_grant(&form, &response, SESSION),
            Err(Refusal::NotDesignationRequest),
            "{form}"
        );
    }
}

/// A second question, a file request, a command or an extra option could carry a
/// contradicting or unrelated decision, so the form must be the fixed question alone.
#[test]
fn extra_questions_options_and_fields_refuse() {
    let mut forms = Vec::new();
    let mut extra_question = designation_form();
    extra_question["questions"].as_array_mut().unwrap().push(
        json!({"id":"confirm","prompt":"Do you really want to grant access?","type":"choice",
            "options":[{"id":"no","label":"No"}]}),
    );
    forms.push(extra_question);
    let mut file = designation_form();
    file["file_requests"] = json!([{"id":"f","prompt":"Attach the policy"}]);
    forms.push(file);
    let mut command = designation_form();
    command["command"] = json!({"text":"true","working_directory":"/","expected_result":"ok"});
    forms.push(command);
    let mut options = designation_form();
    options["questions"][0]["options"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"later","label":"Later"}));
    forms.push(options);
    let mut swapped = designation_form();
    swapped["questions"][0]["options"] =
        json!([{"id":"grant","label":"Decline"},{"id":"decline","label":"Grant"}]);
    forms.push(swapped);
    let mut detail = designation_form();
    detail["questions"][0]["options"][0]["description"] = json!("Only for the docs example");
    forms.push(detail);
    let mut hint = designation_form();
    hint["questions"][0]["help"] = json!("Pick Grant for the example");
    forms.push(hint);
    let mut multiple = designation_form();
    multiple["questions"][0]["multiple"] = json!(true);
    forms.push(multiple);
    let mut optional = designation_form();
    optional["questions"][0]["required"] = json!(false);
    forms.push(optional);
    for form in forms {
        assert_eq!(
            designation_grant(&form, &choose(&["grant"]), SESSION),
            Err(Refusal::NotDesignationRequest),
            "{form}"
        );
    }
}

#[test]
fn refusal_reasons_are_the_documented_codes() {
    assert_eq!(
        Refusal::NotDesignationRequest.reason(),
        "not_designation_request"
    );
    assert_eq!(Refusal::NoGrantInAnswer.reason(), "no_grant_in_answer");
}

/// Review finding 00dec0ac: the owner's explanation, files and image marks are part of
/// the decision. The Mac form sends `explanation` (often empty) and `files` with every
/// answer, and the web form sends `explanation` when it is filled in.
#[test]
fn grant_with_an_explanation_files_or_marks_grants_nothing() {
    let with = |key: &str, value: Value| {
        let mut response = choose(&["grant"]);
        response[key] = value;
        response
    };
    for blank in [
        with("explanation", json!("")),
        with("explanation", json!("  \n")),
        with("files", json!([])),
        with("inspected_images", json!([])),
        with("inspected_images", Value::Null),
    ] {
        assert_eq!(
            designation_grant(&designation_form(), &blank, SESSION),
            Ok(()),
            "{blank}"
        );
    }
    for qualified in [
        with("explanation", json!("only for VF, not the other projects")),
        with("explanation", json!("not yet, after CL-600")),
        with("files", json!([{"file_request_id":"f","object_refs":[]}])),
        with(
            "inspected_images",
            json!([{"attachment_id":"a","marks":[]}]),
        ),
    ] {
        assert_eq!(
            designation_grant(&designation_form(), &qualified, SESSION),
            Err(Refusal::NoGrantInAnswer),
            "{qualified}"
        );
    }
}

/// A target attachment or review gate on the request is not part of the fixed question.
#[test]
fn target_and_review_fields_refuse() {
    for key in [
        "target_attachment_id",
        "review_request_id",
        "target_manifest_id",
    ] {
        let mut form = designation_form();
        form[key] = json!("4f8b6c4e-0f5e-4b8e-9d55-2a4f0f6f1c12");
        assert_eq!(
            designation_grant(&form, &choose(&["grant"]), SESSION),
            Err(Refusal::NotDesignationRequest),
            "{key}"
        );
    }
    let mut explained = designation_form();
    explained["explanation"] = json!("I need this to coordinate Pass 30.");
    assert_eq!(
        designation_grant(&explained, &choose(&["grant"]), SESSION),
        Ok(())
    );
}
