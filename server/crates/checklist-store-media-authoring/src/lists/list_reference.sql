SELECT jsonb_build_object('id',id,'revision',revision,'target_id',target_id,'order',item_order,
    'decision_id',decision_id,'disposition',disposition,
    '_manifest_revision',target_revision,'_manifest_basis',review_basis_signature)
FROM selected ORDER BY
