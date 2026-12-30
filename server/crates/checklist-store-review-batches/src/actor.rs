use super::*;

pub(crate) fn borrowed<'a>(subject: &'a Subject<'a>) -> Subject<'a> {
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
