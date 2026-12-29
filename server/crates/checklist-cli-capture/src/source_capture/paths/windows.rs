//! Windows NTFS reparse-point-safe workspace path operations.

use super::{Observation, refused};
use checklist_client::transport::win32::fs as win_fs;
pub(in super::super) use win_fs::{
    is_not_dir_error, open_canonical_root as open_git_root, open_canonical_root as open_root,
};
use std::{fs::File, io};

pub(in super::super) struct Leaf<'a> {
    root: &'a File,
    path: String,
}

impl<'a> Leaf<'a> {
    pub(in super::super) fn at(root: &'a File, path: &str) -> io::Result<Self> {
        win_fs::split_relative(path)?;
        Ok(Self {
            root,
            path: path.to_owned(),
        })
    }

    pub(in super::super) fn stat(&self) -> io::Result<Observation> {
        let (_, info) = win_fs::open_beneath_no_reparse(self.root, &self.path, false, true)?;
        Ok(Observation::from_win_info(info))
    }

    pub(in super::super) fn open_file(&self, expected: &Observation) -> io::Result<File> {
        let (file, info) = win_fs::open_beneath_no_reparse(self.root, &self.path, true, false)?;
        if Observation::from_win_info(info) != *expected || expected.links != 1 {
            return Err(refused("SOURCE_CHANGED"));
        }
        Ok(file)
    }

    pub(in super::super) fn read_link(&self, expected: &Observation) -> io::Result<String> {
        let (_, info) = win_fs::open_beneath_no_reparse(self.root, &self.path, false, true)?;
        if Observation::from_win_info(info) != *expected {
            return Err(refused("SOURCE_CHANGED"));
        }
        win_fs::read_link_target(self.root, &self.path)
    }
}
