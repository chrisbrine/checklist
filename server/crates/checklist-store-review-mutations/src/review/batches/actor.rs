use super::*;

pub(in crate::review) fn actor(subject: &Subject<'_>) -> Actor {
    let (principal, issuer, generation, proof) = match subject {
        Subject::Agent {
            session,
            principal,
            generation,
        } => (*principal, *session, *generation, None),
        Subject::Owner { principal, proof } => (*principal, "", 0, Some(*proof)),
    };
    Actor {
        principal: principal.into(),
        issuer: issuer.into(),
        generation,
        key_version: 0,
        proof,
        command_id: String::new(),
    }
}

pub(in crate::review) fn borrowed<'a>(subject: &'a Subject<'a>) -> Subject<'a> {
    match subject {
        Subject::Agent {
            session,
            principal,
            generation,
        } => Subject::Agent {
            session,
            principal,
            generation: *generation,
        },
        Subject::Owner { principal, proof } => Subject::Owner {
            principal,
            proof: *proof,
        },
    }
}
