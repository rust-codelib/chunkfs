use chunkfs::bench::MeasureResult;
#[cfg(not(unix))]
use same_file::Handle as FileId;
use std::fs::{File, Metadata};
use std::io;
use std::path::{Path, PathBuf};

// Keep only the device and inode on Unix so large fill lists do not exhaust
// file descriptors. Windows requires live handles for stable file identities.
#[cfg(unix)]
#[derive(PartialEq)]
struct FileId(u64, u64);

#[cfg(unix)]
impl FileId {
    fn from_path(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self::from_metadata(&std::fs::metadata(path)?))
    }

    fn from_metadata(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(metadata.dev(), metadata.ino())
    }
}

pub(crate) struct DistributionPath<'a> {
    directory: &'a Path,
    index: usize,
    version: usize,
}

impl DistributionPath<'_> {
    fn path(&self) -> PathBuf {
        let index = self.index;
        let name = match self.version {
            0 => format!("distribution.{index}.json"),
            version => format!("distribution.{index}.{version}.json"),
        };
        self.directory.join(name)
    }
}

pub(crate) struct ReportInputs<'a> {
    files: Vec<(&'a Path, FileId)>,
    hint: &'static str,
}

impl<'a> ReportInputs<'a> {
    pub(crate) fn new(hint: &'static str) -> Self {
        Self {
            files: Vec::new(),
            hint,
        }
    }

    pub(crate) fn add(&mut self, path: &'a Path) -> io::Result<()> {
        self.files.push((path, FileId::from_path(path)?));
        Ok(())
    }

    fn check_report(&self, report: &Path, report_id: FileId) -> io::Result<()> {
        for (input, input_id) in &self.files {
            if report_id == *input_id {
                let message = format!(
                    "cannot write report '{}' because it points to the input dataset '{}'. {}",
                    report.display(),
                    input.display(),
                    self.hint
                );
                return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
            }
        }
        Ok(())
    }

    // On Unix, use stat because opening a FIFO for reading would wait for a writer.
    pub(crate) fn check_existing(&self, report: &Path) -> io::Result<()> {
        match FileId::from_path(report) {
            Ok(id) => self.check_report(report, id),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            // Windows opens paths for reading, but existing reports can be write-only.
            #[cfg(not(unix))]
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                let file = File::options().append(true).open(report)?;
                self.check_report(report, FileId::from_file(file)?)
            }
            Err(error) => Err(error),
        }
    }

    // Paths may change during measurement. Check the actual file before appending or truncating.
    fn check_open_file(&self, report: &Path, file: &File) -> io::Result<Metadata> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        let id = FileId::from_metadata(&metadata);
        #[cfg(not(unix))]
        let id = FileId::from_file(file.try_clone()?)?;
        self.check_report(report, id)?;
        Ok(metadata)
    }

    pub(crate) fn open_csv(&self, report: &Path) -> io::Result<File> {
        let file = MeasureResult::open_csv(report)?;
        self.check_open_file(report, &file)?;
        Ok(file)
    }

    // Keep devices and FIFOs available for redirection. Reject input aliases
    // even when we could skip them.
    fn distribution_occupied(&self, path: &Path) -> io::Result<bool> {
        match path.metadata() {
            Ok(metadata) if metadata.is_dir() => Ok(true),
            Ok(metadata) => {
                #[cfg(unix)]
                self.check_report(path, FileId::from_metadata(&metadata))?;
                #[cfg(not(unix))]
                self.check_existing(path)?;
                Ok(metadata.is_file())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.is_symlink()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn plan_distribution<'d>(
        &self,
        directory: &'d Path,
        index: usize,
    ) -> io::Result<DistributionPath<'d>> {
        let mut output = DistributionPath {
            directory,
            index,
            version: 0,
        };
        while self.distribution_occupied(&output.path())? {
            output.version += 1;
        }
        Ok(output)
    }

    pub(crate) fn create_distribution(&self, mut output: DistributionPath<'_>) -> io::Result<File> {
        loop {
            let path = output.path();
            match File::create_new(&path) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                result => return result,
            }

            if !self.distribution_occupied(&path)? {
                // The path may have changed since stat. Check the actual file.
                let file = File::options().write(true).open(&path)?;
                let metadata = self.check_open_file(&path, &file)?;
                if !metadata.is_file() && !metadata.is_dir() {
                    return Ok(file);
                }
            }
            output.version += 1;
        }
    }

    pub(crate) fn open_distribution(&self, report: &Path) -> io::Result<File> {
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(report)?;
        if self.check_open_file(report, &file)?.is_file() {
            file.set_len(0)?;
        }
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_distribution_plans_create_distinct_files() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = ReportInputs::new("");
        let first = inputs.plan_distribution(dir.path(), 0).unwrap();
        let second = inputs.plan_distribution(dir.path(), 0).unwrap();
        inputs.create_distribution(first).unwrap();
        inputs.create_distribution(second).unwrap();
        assert!(dir.path().join("distribution.0.json").is_file());
        assert!(dir.path().join("distribution.0.1.json").is_file());
    }

    #[test]
    fn a_report_linked_to_the_dataset_after_the_first_check_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let (report, dataset) = (dir.path().join("report.csv"), dir.path().join("input"));
        std::fs::write(&dataset, "data").unwrap();
        let mut inputs = ReportInputs::new("");
        inputs.add(&dataset).unwrap();

        let planned = inputs.plan_distribution(dir.path(), 0).unwrap();
        std::fs::hard_link(&dataset, planned.path()).unwrap();
        let error = inputs.create_distribution(planned).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);

        inputs.open_csv(&report).unwrap();
        std::fs::remove_file(&report).unwrap();
        std::fs::hard_link(&dataset, &report).unwrap();

        let error = inputs.open_csv(&report).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let error = inputs.open_distribution(&report).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&dataset).unwrap(), b"data");
    }
}
