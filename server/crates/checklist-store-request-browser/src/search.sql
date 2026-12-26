WITH visible AS MATERIALIZED (
  SELECT r.project_id,r.id,r.task_id,r.created_at,scope.notes,
    CASE WHEN $2<>'' THEN r.form END AS form,
    CASE WHEN $2<>'' THEN r.details END AS details,r.form_revision,
    CASE WHEN scope.tickets THEN t.title END AS ticket_title,
