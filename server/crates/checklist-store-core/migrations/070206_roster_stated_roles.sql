CREATE TABLE checklist.roster_session_roles (
    session_id checklist.entity_id PRIMARY KEY REFERENCES checklist.sessions ON DELETE CASCADE,
    statement jsonb NOT NULL
);

CREATE TABLE checklist.roster_attempt_roles (
    project_id checklist.entity_id NOT NULL,
    attempt_id checklist.entity_id NOT NULL,
    statement jsonb NOT NULL,
    PRIMARY KEY (project_id, attempt_id),
    FOREIGN KEY (project_id, attempt_id) REFERENCES checklist.attempts ON DELETE CASCADE
);

CREATE TABLE checklist.roster_orchestration_roles (
    project_id checklist.entity_id NOT NULL,
    orchestration_id checklist.entity_id NOT NULL,
    statement jsonb NOT NULL,
    PRIMARY KEY (project_id, orchestration_id),
    FOREIGN KEY (project_id, orchestration_id) REFERENCES checklist.triage_orchestrations ON DELETE CASCADE
);
