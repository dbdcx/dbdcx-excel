//! An Excel file of an external source. It is a zip archive, of which only those parts are in memory that are needed: the
//! directory, what describes the workbook, and a sheet, but no other sheets or images.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dbdcx::Error;
use dbdcx::functions::HostContext;
use dbdcx::runtime::external_sources::{ExternalSource, ExternalSourceReader};
use zip::ZipArchive;

use crate::memory;

/// The bytes of a read. Files that are not larger are read at once.
const PIECE: u64 = 1024 * 1024;
/// The reads at the same time.
const READS: usize = 4;
/// The beginning of a file, which tells encrypted files.
const HEAD: u64 = 512;
/// The end of a file. It has the directory of most files, and in all of them where the directory is.
const TAIL: u64 = 128 * 1024;

#[derive(Default)]
struct Loaded {
    /// By their offsets; they do not overlap
    ranges: BTreeMap<u64, Vec<u8>>,
    /// The first byte that was read but is not here
    missing: Option<u64>,
}

/// What is in memory of a file. Reading anything else is an error, and noted.
#[derive(Clone)]
pub struct File {
    loaded: Arc<Mutex<Loaded>>,
    size: u64,
    position: u64,
}

impl File {
    fn loaded(&self) -> MutexGuard<'_, Loaded> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Read for File {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.size || buffer.is_empty() {
            return Ok(0);
        }
        let mut loaded = self.loaded();
        let range = loaded.ranges.range(..=self.position).next_back();
        let bytes = range.and_then(|(offset, bytes)| bytes.get((self.position - offset) as usize..));
        let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) else {
            loaded.missing.get_or_insert(self.position);
            return Err(io::Error::other("this part of the file is not loaded"));
        };
        let length = bytes.len().min(buffer.len());
        buffer[..length].copy_from_slice(&bytes[..length]);
        drop(loaded);
        self.position += length as u64;
        Ok(length)
    }
}

impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => self.size.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or(ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// Loads the parts of a file.
pub struct Loader {
    file: File,
    /// None if the whole file is loaded
    reader: Option<ExternalSourceReader>,
    /// Where the entries of the archive and its directory begin, in order; empty until the directory is known
    parts: Vec<u64>,
}

impl Loader {
    /// Opens a source. Sources without random access and small ones are loaded.
    pub async fn open(source: &ExternalSource, cx: &HostContext) -> Result<Self, Error> {
        if !source.random_access {
            return Self::stream(source, cx).await;
        }
        let reader = cx.open_external_source(source).await?;
        let size = reader.size().await?;
        let mut loader = Self::new(size, Some(reader));
        if size <= PIECE {
            loader.load(Some(0..size)).await?;
            loader.reader = None;
        } else {
            loader.load([0..HEAD, size - TAIL..size]).await?;
        }
        Ok(loader)
    }

    fn new(size: u64, reader: Option<ExternalSourceReader>) -> Self {
        let file = File {
            loaded: Arc::default(),
            size,
            position: 0,
        };
        Self {
            file,
            reader,
            parts: vec![],
        }
    }

    async fn stream(source: &ExternalSource, cx: &HostContext) -> Result<Self, Error> {
        let mut stream = cx.stream_external_source(source).await?;
        let mut file = vec![];
        while let Some(piece) = stream.next().await? {
            file.try_reserve(piece.len()).map_err(|_| memory::too_large())?;
            file.extend_from_slice(&piece);
        }
        file.shrink_to_fit();
        let loader = Self::new(file.len() as u64, None);
        loader.file.loaded().ranges.insert(0, file);
        Ok(loader)
    }

    /// Reads the directory of the archive. Without one, the file is no archive, and all of it is loaded then.
    pub async fn directory(&mut self) -> Result<Option<ZipArchive<File>>, Error> {
        let Ok(archive) = self.read(ZipArchive::new).await? else {
            return Ok(None);
        };
        let entries = (0..archive.len()).filter_map(|entry| archive.by_index_data(entry).ok());
        self.parts = entries.map(|entry| entry.header_start()).collect();
        self.parts.push(archive.central_directory_start());
        self.parts.sort_unstable();
        Ok(Some(archive))
    }

    /// Loads the entries that begin at these offsets.
    pub async fn entries(&mut self, offsets: impl Iterator<Item = u64>) -> Result<(), Error> {
        let parts: Vec<_> = offsets.filter_map(|offset| self.rest_of_part(offset)).collect();
        self.load(parts).await
    }

    /// Calls a function that reads the file, again and again until everything that it reads is loaded. Returns its last
    /// result.
    pub async fn read<T>(&mut self, mut read: impl FnMut(File) -> T) -> Result<T, Error> {
        loop {
            let result = read(self.file.clone());
            if !self.load_missing().await? {
                return Ok(result);
            }
        }
    }

    /// Loads the part that the last reads missed; false if they missed none.
    pub async fn load_missing(&mut self) -> Result<bool, Error> {
        let Some(missing) = self.file.loaded().missing.take() else {
            return Ok(false);
        };
        let part = self.rest_of_part(missing);
        self.load(part).await?;
        Ok(true)
    }

    /// What is not loaded of a part, from this offset.
    fn rest_of_part(&self, offset: u64) -> Option<Range<u64>> {
        let loaded = self.file.loaded();
        // Behind what is loaded, e.g. the head of the file
        let before = loaded.ranges.range(..=offset).next_back();
        let start = before.map_or(offset, |(begin, bytes)| offset.max(begin + bytes.len() as u64));
        let next_loaded = loaded.ranges.range(start..).next().map(|(begin, _)| *begin);
        let next_loaded = next_loaded.unwrap_or(self.file.size);
        let next_part = self.parts.iter().copied().find(|part| *part > offset);
        let end = next_part.map_or(next_loaded, |part| part.min(next_loaded));
        if !self.parts.is_empty() {
            return (start < end).then_some(start..end);
        }
        // The directory is not found yet, which is at the end. Twice as much each time: a file that is no archive has none
        let twice = self.file.size.saturating_sub(2 * (self.file.size - end));
        let first = before.map_or(0, |(begin, bytes)| begin + bytes.len() as u64);
        let start = start.min(twice).max(first);
        (start < end).then_some(start..end)
    }

    /// Loads ranges that are not loaded yet, with several reads at the same time.
    async fn load(&mut self, ranges: impl IntoIterator<Item = Range<u64>>) -> Result<(), Error> {
        let Some(reader) = &self.reader else {
            return Ok(());
        };
        let mut ranges: Vec<_> = ranges.into_iter().collect();
        // Those next to each other are one
        ranges.sort_unstable_by_key(|range| range.start);
        ranges.dedup_by(|next, range| {
            let adjacent = next.start <= range.end;
            if adjacent {
                range.end = range.end.max(next.end);
            }
            adjacent
        });
        let pieces = ranges.iter().flat_map(|range| {
            let starts = (range.start..range.end).step_by(PIECE as usize);
            starts.map(|start| (start, PIECE.min(range.end - start) as u32))
        });
        let mut pieces = pieces.map(|(start, length)| (length, reader.start_read(start, length)));
        let mut reads: VecDeque<_> = pieces.by_ref().take(READS).collect();
        for range in &ranges {
            let length = range.end - range.start;
            let mut bytes = vec![];
            usize::try_from(length)
                .ok()
                .and_then(|length| bytes.try_reserve_exact(length).ok())
                .ok_or_else(memory::too_large)?;
            memory::check(0)?;
            while (bytes.len() as u64) < length {
                let Some((expected, read)) = reads.pop_front() else {
                    break;
                };
                let piece = read.finish().await?;
                if piece.len() != expected as usize {
                    return Err(Error::new("the file changed while it was read"));
                }
                bytes.extend_from_slice(&piece);
                reads.extend(pieces.next());
            }
            self.file.loaded().ranges.insert(range.start, bytes);
        }
        Ok(())
    }

    /// Frees what is loaded. It is loaded again if it is read, unless the whole file was loaded at once.
    pub fn free(&mut self) {
        if self.reader.is_some() {
            self.file.loaded().ranges.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loader(size: u64, loaded: &[(u64, usize)], parts: &[u64]) -> Loader {
        let mut loader = Loader::new(size, None);
        let ranges = loaded.iter().map(|(offset, length)| (*offset, vec![1; *length]));
        loader.file.loaded().ranges.extend(ranges);
        loader.parts = parts.to_vec();
        loader
    }

    #[test]
    fn reads_note_what_is_missing() {
        let loader = loader(10, &[(0, 2), (2, 2), (8, 2)], &[]);
        let mut file = loader.file.clone();
        let mut buffer = [0; 4];
        file.read_exact(&mut buffer).unwrap();
        assert_eq!(buffer, [1; 4], "across ranges");
        assert!(file.read(&mut buffer).is_err());
        assert_eq!(loader.file.loaded().missing.take(), Some(4));
        file.seek(SeekFrom::End(-1)).unwrap();
        assert_eq!(file.read(&mut buffer).unwrap(), 1);
        assert_eq!(file.read(&mut buffer).unwrap(), 0, "the end");
        assert_eq!(loader.file.loaded().missing, None);
        assert!(file.seek(SeekFrom::Current(-11)).is_err());
    }

    #[test]
    fn a_part_is_loaded_up_to_the_next_one() {
        let loader = loader(1000, &[(0, 10), (900, 100)], &[0, 50, 200, 850]);
        assert_eq!(loader.rest_of_part(0), Some(10..50), "without the head");
        assert_eq!(loader.rest_of_part(50), Some(50..200));
        assert_eq!(loader.rest_of_part(850), Some(850..900), "without the tail");
        assert_eq!(loader.rest_of_part(900), None);
    }

    #[test]
    fn the_directory_is_searched_from_the_end() {
        let search = |loaded| loader(1000, loaded, &[]);
        assert_eq!(search(&[(0, 10), (900, 100)]).rest_of_part(890), Some(800..900));
        assert_eq!(search(&[(0, 10), (900, 100)]).rest_of_part(300), Some(300..900));
        assert_eq!(search(&[(0, 10), (400, 600)]).rest_of_part(390), Some(10..400));
    }
}
