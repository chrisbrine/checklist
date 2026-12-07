SELECT NOT (EXISTS (SELECT FROM checklist.issuer_bindings)
OR EXISTS (SELECT FROM checklist.issuer_keys)
OR EXISTS (SELECT FROM checklist.identity_owner_state))
