use super::*;
use crate::{
    admission::TransactionWork,
    project_transfer::{ObjectStageReader, StagedIcon},
    projects::Fault,
};

impl BoundOperation<'_> {
    pub(super) async fn import_icon(
        &self,
        stages: Option<&ObjectStageReader>,
        lease: &mut Lease,
    ) -> Result<(), Error> {
        let ReceiptBody::Inline(intent) = &self.run.intent else {
            return Err(Error::Conflict);
        };
        let args = &intent["args"];
        let upload = projects::icon_upload(args).map_err(|_| Error::Conflict)?;
        let authority = (self.subject.caller(), self.scope);
        let prepared = prepare(stages, authority, upload).await;
        self.service.store.renew_job(lease).await?;
        self.service
            .store
            .finish_operation(authority, self.run, lease, self.policy, async |db| {
                let prepared = async {
                    let (staged, size) = prepared?;
                    let incarnation = self.service.store.identity().incarnation;
                    staged
                        .recheck(db, authority, incarnation, upload)
                        .await
                        .map_err(stage_fault)?;
                    let actor = self.actor(db, intent).await?;
                    Ok((staged, size, actor))
                }
                .await;
                match prepared {
                    Ok((staged, size, actor)) => {
                        let (object, version, sha256) = staged.object();
                        let icon = projects::ProjectIcon {
                            object,
                            version,
                            sha256,
                            size,
                        };
                        projects::finish_icon(db, self.project, args, &actor, icon).await
                    }
                    Err(Fault::Rule(code, body)) => Ok(TransactionWork::new(Terminal::Failure {
                        code: code.to_owned(),
                        body: Some(ReceiptBody::Inline(body)),
                    })),
                    Err(Fault::Store(error)) => Err(error),
                }
            })
            .await
    }
}

async fn prepare(
    stages: Option<&ObjectStageReader>,
    authority: (Caller<'_>, Scope<'_>),
    upload: Uuid,
) -> Result<(StagedIcon, (u32, u32)), Fault> {
    let stages = stages.ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
    let (staged, bytes) = stages
        .load_icon(authority, upload)
        .await
        .map_err(stage_fault)?;
    let size = validated_png_size(&bytes).ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    Ok((staged, size))
}

fn stage_fault(error: Error) -> Fault {
    match error {
        Error::NotFound => Fault::code("FILE_ACCESS_REQUIRED"),
        Error::Conflict => Fault::code("SOURCE_CHANGED"),
        error => error.into(),
    }
}

fn validated_png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let ihdr = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")?;
    let width = u32::from_be_bytes(ihdr.get(..4)?.try_into().ok()?);
    let height = u32::from_be_bytes(ihdr.get(4..8)?.try_into().ok()?);
    ((1..=256).contains(&width)
        && (1..=256).contains(&height)
        && checklist_store_media_intake::validate_project_icon(bytes)
        && static_png_chunks(bytes.get(8..)?))
    .then_some((width, height))
}

fn static_png_chunks(mut chunks: &[u8]) -> bool {
    // The media inspector validates the decoded raster. Keep animation and
    // compressed auxiliary data out of the exact bytes sent to icon renderers.
    while let Some(header) = chunks.first_chunk::<8>() {
        let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let Some(end) = size.checked_add(12) else {
            return false;
        };
        let Some(rest) = chunks.get(end..) else {
            return false;
        };
        if !matches!(
            (&header[4..], size),
            (b"IHDR", 13)
                | (b"PLTE" | b"IDAT" | b"tRNS", _)
                | (b"gAMA", 4)
                | (b"cHRM", 32)
                | (b"pHYs", 9)
                | (b"sRGB", 1)
        ) {
            return &header[4..] == b"IEND" && size == 0 && rest.is_empty();
        }
        chunks = rest;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::validated_png_size;

    const ICON: [u8; 70] = [
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xe0,
        0x92, 0x34, 0xfa, 0x0f, 0x00, 0x01, 0xdb, 0x01, 0x55, 0xda, 0xc7, 0x1a, 0x35, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn icon_requires_a_complete_bounded_png() {
        assert_eq!(validated_png_size(&ICON), Some((1, 1)));
        assert_eq!(validated_png_size(&ICON[..30]), None);
        let mut corrupted = ICON;
        corrupted[47] ^= 1;
        assert_eq!(validated_png_size(&corrupted), None);
        let mut oversized = ICON;
        oversized[16..20].copy_from_slice(&257_u32.to_be_bytes());
        assert_eq!(validated_png_size(&oversized), None);
        let mut animated = ICON.to_vec();
        animated.splice(
            33..33,
            [
                0, 0, 0, 8, b'a', b'c', b'T', b'L', 0, 0, 0, 1, 0, 0, 0, 0, 0xb4, 0x2d, 0xe9, 0xa0,
            ],
        );
        assert_eq!(validated_png_size(&animated), None);
    }
}
