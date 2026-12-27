//! The pictures of one page in shared memory: a `memfd` with a few slots of BGRA rows.
//!
//! Bridge makes it and seals its size, so the helper cannot shrink it under a reader. Both sides
//! use `pread` and `pwrite`, not a mapping: one copy each way, and no memory that another process
//! changes behind a Rust reference. A slot belongs to the helper until it says `Frame`, and to
//! Bridge until it says `Release`.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::fs::{MemfdFlags, SealFlags};

/// Pictures of a page on their way at once: one being drawn, one waiting, one being read.
pub const SLOTS: u8 = 3;

/// The shared pictures of one page.
#[derive(Debug)]
pub struct FrameStore {
    memory: OwnedFd,
    frame: usize,
}

fn frame_bytes(width: u32, height: u32) -> usize {
    width as usize * height as usize * 4
}

fn wrong(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

impl FrameStore {
    /// Makes the memory for pages of `width` by `height` pixels.
    pub fn create(width: u32, height: u32) -> io::Result<Self> {
        let frame = frame_bytes(width, height);
        let memory = rustix::fs::memfd_create(
            "moonbase-page",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING | MemfdFlags::NOEXEC_SEAL,
        )
        // `NOEXEC_SEAL` came with Linux 6.3.
        .or_else(|_| rustix::fs::memfd_create("moonbase-page", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING))?;
        rustix::fs::ftruncate(&memory, (frame * usize::from(SLOTS)) as u64)?;
        rustix::fs::fcntl_add_seals(&memory, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        Ok(Self { memory, frame })
    }

    /// Takes the memory the other side made. Refused when it is too small for the page.
    pub fn adopt(memory: OwnedFd, width: u32, height: u32) -> io::Result<Self> {
        let frame = frame_bytes(width, height);
        let size = rustix::fs::fstat(&memory)?.st_size;
        if u64::try_from(size).unwrap_or(0) < (frame * usize::from(SLOTS)) as u64 {
            return Err(wrong("the shared memory is too small for the page"));
        }
        Ok(Self { memory, frame })
    }

    fn offset(&self, slot: u8) -> io::Result<u64> {
        if slot >= SLOTS {
            return Err(wrong("no such slot"));
        }
        Ok(self.frame as u64 * u64::from(slot))
    }

    /// Puts a whole picture into `slot`.
    pub fn write(&self, slot: u8, picture: &[u8]) -> io::Result<()> {
        let mut offset = self.offset(slot)?;
        if picture.len() != self.frame {
            return Err(wrong("the picture has another size than the page"));
        }
        let mut rest = picture;
        while !rest.is_empty() {
            let count = rustix::io::pwrite(&self.memory, rest, offset)?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            offset += count as u64;
            rest = &rest[count..];
        }
        Ok(())
    }

    /// The picture in `slot`.
    pub fn read(&self, slot: u8) -> io::Result<Vec<u8>> {
        let start = self.offset(slot)?;
        let mut picture = Vec::with_capacity(self.frame);
        while picture.len() < self.frame {
            let at = start + picture.len() as u64;
            let left = self.frame - picture.len();
            // The allocation may be larger than asked for: a frame never takes bytes of the next.
            let count = if picture.capacity() - picture.len() == left {
                rustix::io::pread(&self.memory, rustix::buffer::spare_capacity(&mut picture), at)?
            } else {
                let mut tail = vec![0; left];
                let count = rustix::io::pread(&self.memory, &mut tail, at)?;
                picture.extend_from_slice(&tail[..count]);
                count
            };
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(picture)
    }
}

impl AsFd for FrameStore {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.memory.as_fd()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_picture_comes_out_of_the_slot_it_went_into() {
        let ours = FrameStore::create(3, 2).unwrap();
        let theirs = FrameStore::adopt(ours.as_fd().try_clone_to_owned().unwrap(), 3, 2).unwrap();
        for slot in 0..SLOTS {
            theirs.write(slot, &[slot + 1; 24]).unwrap();
        }
        for slot in 0..SLOTS {
            assert_eq!(ours.read(slot).unwrap(), vec![slot + 1; 24]);
        }
    }

    #[test]
    fn a_wrong_slot_or_size_is_refused() {
        let store = FrameStore::create(2, 2).unwrap();
        assert!(store.read(SLOTS).is_err());
        assert!(store.write(SLOTS, &[0; 16]).is_err());
        assert!(store.write(0, &[0; 15]).is_err());
        assert!(FrameStore::adopt(store.as_fd().try_clone_to_owned().unwrap(), 4, 4).is_err());
    }

    #[test]
    fn the_other_side_cannot_change_the_size() {
        let store = FrameStore::create(2, 2).unwrap();
        assert!(rustix::fs::ftruncate(&store, 1).is_err());
        assert!(rustix::fs::ftruncate(&store, 4096).is_err());
    }
}
