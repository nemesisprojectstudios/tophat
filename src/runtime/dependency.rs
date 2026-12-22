// SPDX-License-Identifier: Apache-2.0

//! Dependency-ordered mapping for local Android ELF libraries.
//!
//! System dependencies are left to the filtered host/synthetic resolver.
//! Local dependencies must be regular files beside the requesting library;
//! cycles, links, path traversal and incompatible ELF identities are errors.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use crate::elfid::{DynamicSymbol, ElfFile, PT_LOAD, SHN_ABS, SHN_UNDEF};

use super::elf_mapper::ExecutableElf;
use super::linker::LinkerRegistry;

pub struct DependencyLibrary {
    pub name: String,
    pub elf: ElfFile,
    pub executable: ExecutableElf,
    exports: HashMap<String, u64>,
}

#[derive(Default)]
pub struct DependencySet {
    libraries: Vec<DependencyLibrary>,
}

impl DependencySet {
    pub fn empty() -> DependencySet {
        DependencySet::default()
    }

    pub fn len(&self) -> usize {
        self.libraries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.libraries.is_empty()
    }

    pub fn libraries(&self) -> &[DependencyLibrary] {
        &self.libraries
    }

    pub fn resolve_symbol(&self, name: &str) -> Option<u64> {
        self.libraries
            .iter()
            .find_map(|library| library.exports.get(name).copied())
    }

    pub fn load<F>(
        root: &ElfFile,
        directory: &Path,
        registry: &LinkerRegistry,
        host_atoi_matches_bionic: bool,
        mut host: F,
    ) -> Result<DependencySet, String>
    where
        F: FnMut(&str) -> Option<usize>,
    {
        let root_soname = root.soname()?.unwrap_or_else(|| "libroblox.so".to_string());
        let mut collector = Collector::new(root, root_soname);
        for needed in root.needed_libraries()? {
            validate_needed_name(&needed)?;
            if let Some(path) = local_dependency(directory, &needed)? {
                collector.collect(&path, &needed)?;
            }
        }

        let mut libraries = Vec::with_capacity(collector.pending.len());
        for pending in collector.pending {
            let soname = pending.name.clone();
            let executable = ExecutableElf::map(&pending.elf, |name, _| {
                if let Some(address) = resolve_mapped(&libraries, name)? {
                    return Ok(Some(address));
                }
                Ok(registry
                    .resolve_symbol_with(&soname, name, host_atoi_matches_bionic, &mut host)
                    .map(|address| address as u64))
            })?;
            let exports = exported_symbols(&pending.elf, &executable)?;
            libraries.push(DependencyLibrary {
                name: soname,
                elf: pending.elf,
                executable,
                exports,
            });
        }
        Ok(DependencySet { libraries })
    }
}

struct PendingLibrary {
    name: String,
    elf: ElfFile,
}

struct Collector {
    machine: u16,
    is_64: bool,
    little_endian: bool,
    root_soname: String,
    pending: Vec<PendingLibrary>,
    visiting: HashSet<PathBuf>,
    completed: HashSet<PathBuf>,
    names: HashMap<String, PathBuf>,
}

impl Collector {
    fn new(root: &ElfFile, root_soname: String) -> Collector {
        Collector {
            machine: root.machine,
            is_64: root.is_64(),
            little_endian: root.little_endian(),
            root_soname,
            pending: Vec::new(),
            visiting: HashSet::new(),
            completed: HashSet::new(),
            names: HashMap::new(),
        }
    }

    fn collect(&mut self, path: &Path, requested_name: &str) -> Result<(), String> {
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| format!("cannot inspect dependency {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(format!(
                "dependency {} is not a regular file",
                path.display()
            ));
        }
        let canonical = std::fs::canonicalize(path).map_err(|error| {
            format!("cannot canonicalize dependency {}: {error}", path.display())
        })?;
        if self.completed.contains(&canonical) {
            return Ok(());
        }
        if !self.visiting.insert(canonical.clone()) {
            return Err(format!("dependency cycle at {}", path.display()));
        }
        let elf = ElfFile::open(path)?;
        if elf.machine != self.machine
            || elf.is_64() != self.is_64
            || elf.little_endian() != self.little_endian
        {
            return Err(format!(
                "dependency {} has an incompatible ELF identity",
                path.display()
            ));
        }
        let soname = elf.soname()?.unwrap_or_else(|| requested_name.to_string());
        if soname == self.root_soname {
            return Err("dependency cycle through the root library".to_string());
        }
        if let Some(existing) = self.names.get(&soname) {
            if existing != &canonical {
                return Err(format!("duplicate dependency soname {soname}"));
            }
        } else {
            self.names.insert(soname.clone(), canonical.clone());
        }
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        for needed in elf.needed_libraries()? {
            validate_needed_name(&needed)?;
            if let Some(dependency) = local_dependency(directory, &needed)? {
                self.collect(&dependency, &needed)?;
            }
        }
        self.visiting.remove(&canonical);
        self.completed.insert(canonical);
        self.pending.push(PendingLibrary { name: soname, elf });
        Ok(())
    }
}

fn validate_needed_name(name: &str) -> Result<(), String> {
    let path = Path::new(name);
    if name.is_empty()
        || path.is_absolute()
        || path.components().count() != 1
        || !matches!(path.components().next(), Some(Component::Normal(_)))
    {
        return Err(format!("unsafe ELF dependency name {name:?}"));
    }
    Ok(())
}

fn local_dependency(directory: &Path, name: &str) -> Result<Option<PathBuf>, String> {
    let candidate = directory.join(name);
    match std::fs::symlink_metadata(&candidate) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(format!(
                    "dependency {} is not a regular file",
                    candidate.display()
                ));
            }
            Ok(Some(candidate))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "cannot inspect dependency {}: {error}",
            candidate.display()
        )),
    }
}

fn resolve_mapped(libraries: &[DependencyLibrary], name: &str) -> Result<Option<u64>, String> {
    for library in libraries {
        if let Some(address) = library.exports.get(name) {
            return Ok(Some(*address));
        }
        if library.exports.is_empty() {
            if let Some(symbol) = library.elf.dynamic_symbol_named(name)? {
                if let Some(address) = symbol_address(&library.elf, &library.executable, &symbol)? {
                    return Ok(Some(address));
                }
            }
        }
    }
    Ok(None)
}

fn exported_symbols(
    elf: &ElfFile,
    executable: &ExecutableElf,
) -> Result<HashMap<String, u64>, String> {
    let mut exports = HashMap::new();
    let Some(count) = elf.dynamic_symbol_count()? else {
        return Ok(exports);
    };
    for index in 0..count {
        let symbol = elf.dynamic_symbol(index as u32)?;
        if symbol.info >> 4 == 0 || symbol.other & 0x3 != 0 {
            continue;
        }
        if let Some(address) = symbol_address(elf, executable, &symbol)? {
            exports.entry(symbol.name).or_insert(address);
        }
    }
    Ok(exports)
}

fn symbol_address(
    elf: &ElfFile,
    executable: &ExecutableElf,
    symbol: &DynamicSymbol,
) -> Result<Option<u64>, String> {
    if symbol.section_index == SHN_UNDEF || symbol.value == 0 {
        return Ok(None);
    }
    if symbol.section_index == SHN_ABS {
        return Ok(Some(symbol.value));
    }
    let address = executable
        .load_bias()
        .checked_add(symbol.value)
        .ok_or_else(|| format!("symbol {} address is invalid", symbol.name))?;
    let address_wide = address as u128;
    let mapped = elf.program_headers()?.into_iter().any(|header| {
        if header.segment_type != PT_LOAD || header.memory_size == 0 {
            return false;
        }
        let start = executable.load_bias() as u128 + header.virtual_address as u128;
        let end = start + header.memory_size as u128;
        address_wide >= start && address_wide < end
    });
    if !mapped {
        return Err(format!("symbol {} is outside mapped segments", symbol.name));
    }
    Ok(Some(address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elfid::synthetic_dynamic_symbols_elf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "tophat-dependency-{name}-{}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn with_needed(mut bytes: Vec<u8>, name: &str) -> Vec<u8> {
        const STRING_OFFSET: usize = 5;
        bytes.resize(512, 0);
        bytes[272 + STRING_OFFSET..272 + STRING_OFFSET + name.len()]
            .copy_from_slice(name.as_bytes());
        bytes[272 + STRING_OFFSET + name.len()] = 0;
        let string_size = (STRING_OFFSET + name.len() + 1) as u64;
        bytes[200..208].copy_from_slice(&string_size.to_le_bytes());
        bytes[240..248].copy_from_slice(&1u64.to_le_bytes());
        bytes[248..256].copy_from_slice(&(STRING_OFFSET as u64).to_le_bytes());
        bytes
    }

    fn with_mapped_export(mut bytes: Vec<u8>) -> Vec<u8> {
        bytes[320..328].copy_from_slice(&0x100u64.to_le_bytes());
        bytes
    }

    #[test]
    fn loads_local_dependencies_and_exports() {
        let directory = test_directory("load");
        let dependency = with_mapped_export(synthetic_dynamic_symbols_elf());
        std::fs::write(directory.join("libdep.so"), dependency).unwrap();
        let root_bytes = with_needed(synthetic_dynamic_symbols_elf(), "libdep.so");
        let root_path = directory.join("libroblox.so");
        std::fs::write(&root_path, root_bytes).unwrap();
        let root = ElfFile::open(&root_path).unwrap();
        let set =
            DependencySet::load(&root, &directory, &LinkerRegistry::new(), true, |_| None).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.libraries()[0].name, "libdep.so");
        assert!(set.resolve_symbol("foo").is_some());
        drop((set, root));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_cycles_and_unsafe_dependency_names() {
        let directory = test_directory("cycle");
        let root_path = directory.join("libroblox.so");
        std::fs::write(
            &root_path,
            with_needed(synthetic_dynamic_symbols_elf(), "libdep.so"),
        )
        .unwrap();
        std::fs::write(
            directory.join("libdep.so"),
            with_needed(synthetic_dynamic_symbols_elf(), "libroblox.so"),
        )
        .unwrap();
        let root = ElfFile::open(&root_path).unwrap();
        let error =
            match DependencySet::load(&root, &directory, &LinkerRegistry::new(), true, |_| None) {
                Ok(_) => panic!("dependency cycle was accepted"),
                Err(error) => error,
            };
        assert!(error.contains("cycle"));

        let unsafe_root = with_needed(synthetic_dynamic_symbols_elf(), "../escape.so");
        let unsafe_path = directory.join("unsafe.so");
        std::fs::write(&unsafe_path, unsafe_root).unwrap();
        let unsafe_root = ElfFile::open(&unsafe_path).unwrap();
        let error = match DependencySet::load(
            &unsafe_root,
            &directory,
            &LinkerRegistry::new(),
            true,
            |_| None,
        ) {
            Ok(_) => panic!("unsafe dependency name was accepted"),
            Err(error) => error,
        };
        assert!(error.contains("unsafe"));
        drop((root, unsafe_root));
        std::fs::remove_dir_all(directory).unwrap();
    }
}
