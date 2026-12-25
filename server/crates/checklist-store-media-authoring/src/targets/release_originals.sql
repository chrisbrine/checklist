UPDATE checklist.object_references SET active=false WHERE project_id=$1 AND ref_kind=$2
 AND ref_id=$3 AND representation='original' AND active
