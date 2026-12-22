// SPDX-License-Identifier: Apache-2.0

//! Experimental: the player's own PNGs in place of Roblox's textures.
//!
//! The files and their names follow Nightcap's texture_override.cc:
//! `<hash>_<width>x<height>.png`, with the hash of the largest mip's compressed
//! bytes. Only textures that `vulkan_etc2.rs` converts can be replaced. The
//! check happens when Roblox submits an upload, and only for sizes that a file
//! names. Without files, or when turned off, none of these functions are in use.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_void, CStr};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use ash::vk;

use super::vulkan::{cached_host_call, host_function, instance, lock, INSTANCE};
use crate::logger::{info, warn};
use crate::{config, paths, yamlcfg};

const LARGEST_SIDE: u32 = 8192;
/// Pictures kept in RAM for a texture's smaller mips, which may come later.
const KEPT_PICTURES: usize = 4;

/// Tightly packed RGBA8 pixels, the top row first.
#[derive(Debug, PartialEq)]
pub(super) struct Picture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn folder() -> PathBuf {
    paths::get().config_root.join("textures")
}

/// Nightcap's hash (FNV-1a), so its texture packs fit.
pub(super) fn hash(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn file_name(hash: u64, width: u32, height: u32) -> String {
    format!("{hash:016x}_{width}x{height}.png")
}

fn parse_name(name: &str) -> Option<Name> {
    let (hash, size) = name.strip_suffix(".png")?.split_once('_')?;
    let (width, height) = size.split_once('x')?;
    let parsed = (
        u64::from_str_radix(hash, 16).ok()?,
        width.parse().ok()?,
        height.parse().ok()?,
    );
    (file_name(parsed.0, parsed.1, parsed.2) == name).then_some(parsed)
}

fn read_png(file: &Path) -> Result<Picture, String> {
    let explain = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let source = BufReader::new(File::open(file).map_err(|error| explain(&error))?);
    let mut decoder = png::Decoder::new(source);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|error| explain(&error))?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width > LARGEST_SIDE || height > LARGEST_SIDE {
        return Err(explain(&"the picture is too large"));
    }
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| explain(&"the picture is too large"))?;
    let mut data = vec![0; size];
    let frame = reader
        .next_frame(&mut data)
        .map_err(|error| explain(&error))?;
    data.truncate(frame.buffer_size());
    let pixels = match frame.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|p| [*p, *p, *p, 255]).collect(),
        png::ColorType::Indexed => return Err(explain(&"the palette is missing")),
    };
    Ok(Picture {
        width,
        height,
        pixels,
    })
}

fn write_png(file: &Path, picture: &Picture) -> Result<(), String> {
    let explain = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
    let target = BufWriter::new(File::create(file).map_err(|error| explain(&error))?);
    let mut encoder = png::Encoder::new(target, picture.width, picture.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&picture.pixels))
        .map_err(|error| explain(&error))
}

impl Picture {
    /// Writes the picture at another size, each pixel the average of the ones
    /// it covers, into rows that are `stride` bytes apart.
    pub(super) fn resample(&self, width: u32, height: u32, stride: usize, output: &mut [u8]) {
        let covered = |at: u32, source: u32, size: u32| {
            let start = u64::from(at) * u64::from(source) / u64::from(size);
            let end = (u64::from(at) + 1) * u64::from(source) / u64::from(size);
            start as usize..end.max(start + 1) as usize
        };
        for y in 0..height {
            let rows = covered(y, self.height, height);
            for x in 0..width {
                let columns = covered(x, self.width, width);
                let mut sum = [0_u64; 4];
                for row in rows.clone() {
                    let start = row * self.width as usize;
                    let pixels =
                        &self.pixels[(start + columns.start) * 4..(start + columns.end) * 4];
                    for pixel in pixels.as_chunks::<4>().0 {
                        for (sum, value) in sum.iter_mut().zip(pixel) {
                            *sum += u64::from(*value);
                        }
                    }
                }
                let count = (rows.len() * columns.len()) as u64;
                let at = y as usize * stride + x as usize * 4;
                for (output, sum) in output[at..at + 4].iter_mut().zip(sum) {
                    *output = ((sum + count / 2) / count) as u8;
                }
            }
        }
    }
}

struct Mapping {
    address: usize,
    offset: u64,
    /// One past the last mapped byte.
    end: u64,
}

#[derive(Default)]
pub(super) struct Overrides {
    files: HashMap<u64, PathBuf>,
    sizes: HashSet<(u32, u32)>,
    recent: VecDeque<(u64, Arc<Picture>)>,
    saves: Option<PathBuf>,
    saved: HashSet<u64>,
    mappings: HashMap<vk::DeviceMemory, Mapping>,
    buffers: HashMap<vk::Buffer, (vk::DeviceMemory, u64)>,
}

/// The hash and size in a file's name.
type Name = (u64, u32, u32);

fn names_in(folder: &Path) -> Vec<(PathBuf, Option<Name>)> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "png"))
        .map(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let parsed = parse_name(&name);
            (path, parsed)
        })
        .collect()
}

impl Overrides {
    fn new(folder: &Path, replaces: bool, saves: bool) -> Option<Overrides> {
        let mut overrides = Overrides::default();
        for (path, name) in replaces.then(|| names_in(folder)).into_iter().flatten() {
            let Some((hash, width, height)) = name else {
                warn(&format!(
                    "{} replaces nothing; its name has to be <hash>_<width>x<height>.png",
                    path.display()
                ));
                continue;
            };
            overrides.files.insert(hash, path);
            overrides.sizes.insert((width, height));
        }
        if saves {
            let folder = folder.join("saved");
            match std::fs::create_dir_all(&folder) {
                Ok(()) => {
                    let names = names_in(&folder).into_iter();
                    overrides.saved = names.filter_map(|(_, name)| Some(name?.0)).collect();
                    overrides.saves = Some(folder);
                }
                Err(error) => warn(&format!("Cannot save textures: {error}")),
            }
        }
        (!overrides.files.is_empty() || overrides.saves.is_some()).then_some(overrides)
    }

    /// Whether a texture of this size has to be checked.
    pub(super) fn may_use(&self, width: u32, height: u32) -> bool {
        self.saves.is_some() || self.sizes.contains(&(width, height))
    }

    pub(super) fn find(&mut self, hash: u64) -> Option<Arc<Picture>> {
        if let Some((_, picture)) = self.recent.iter().find(|(known, _)| *known == hash) {
            return Some(picture.clone());
        }
        let picture = match read_png(self.files.get(&hash)?) {
            Ok(picture) => Arc::new(picture),
            Err(error) => {
                warn(&format!("Cannot replace a texture: {error}"));
                self.files.remove(&hash);
                return None;
            }
        };
        self.recent.truncate(KEPT_PICTURES - 1);
        self.recent.push_front((hash, picture.clone()));
        Some(picture)
    }

    /// Where to save a texture that was not saved before.
    pub(super) fn save_as(&mut self, hash: u64, width: u32, height: u32) -> Option<PathBuf> {
        let folder = self.saves.as_ref()?;
        let is_new = self.saved.insert(hash);
        is_new.then(|| folder.join(file_name(hash, width, height)))
    }

    /// The bytes of a buffer that Roblox wrote, if its memory is mapped.
    ///
    /// # Safety
    /// The mapping has to stay while the slice is in use.
    pub(super) unsafe fn bytes(&self, buffer: vk::Buffer, start: u64, end: u64) -> Option<&[u8]> {
        let (memory, offset) = self.buffers.get(&buffer)?;
        let mapping = self.mappings.get(memory)?;
        let start = (offset + start).checked_sub(mapping.offset)?;
        if offset + end > mapping.end {
            return None;
        }
        let address = (mapping.address as *const u8).add(start as usize);
        Some(std::slice::from_raw_parts(
            address,
            (offset + end - mapping.offset - start) as usize,
        ))
    }
}

/// None unless the player turned this on and there is something to do.
pub(super) fn overrides() -> Option<&'static Mutex<Overrides>> {
    static OVERRIDES: OnceLock<Option<Mutex<Overrides>>> = OnceLock::new();
    OVERRIDES
        .get_or_init(|| {
            let config = config::load_text();
            let is_on = |name: &str| yamlcfg::get(&config, name).as_deref() == Some("true");
            let overrides = Overrides::new(
                &folder(),
                is_on("assets.texture_overrides"),
                is_on("assets.save_textures"),
            )?;
            info(&format!(
                "Experimental: {} replacement texture(s){}",
                overrides.files.len(),
                if overrides.saves.is_some() {
                    ", and Roblox's own are being saved"
                } else {
                    ""
                }
            ));
            Some(Mutex::new(overrides))
        })
        .as_ref()
}

/// Saves a picture without holding Roblox up.
pub(super) fn save(file: PathBuf, picture: Picture) {
    static WRITER: OnceLock<Mutex<mpsc::Sender<(PathBuf, Picture)>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel::<(PathBuf, Picture)>();
        let writer = std::thread::Builder::new().name("texture-writer".to_string());
        let _ = writer.spawn(move || {
            for (file, picture) in receiver {
                if let Err(error) = write_png(&file, &picture) {
                    warn(&format!("Cannot save a texture: {error}"));
                }
            }
        });
        Mutex::new(sender)
    });
    let _ = lock(writer).send((file, picture));
}

fn with_overrides<T>(change: impl FnOnce(&mut Overrides) -> T) {
    if let Some(overrides) = overrides() {
        change(&mut lock(overrides));
    }
}

const MISSING: vk::Result = vk::Result::ERROR_INITIALIZATION_FAILED;

unsafe extern "system" fn map_memory(
    device: vk::Device,
    memory: vk::DeviceMemory,
    offset: u64,
    size: u64,
    flags: vk::MemoryMapFlags,
    output: *mut *mut c_void,
) -> vk::Result {
    let Some(map) = cached_host_call!(c"vkMapMemory", vk::PFN_vkMapMemory) else {
        return MISSING;
    };
    let result = map(device, memory, offset, size, flags, output);
    if result == vk::Result::SUCCESS {
        let mapping = Mapping {
            address: *output as usize,
            offset,
            // Also right for VK_WHOLE_SIZE.
            end: offset.saturating_add(size),
        };
        with_overrides(|overrides| overrides.mappings.insert(memory, mapping));
    }
    result
}

unsafe extern "system" fn map_memory2(
    device: vk::Device,
    map_info: *const vk::MemoryMapInfoKHR,
    output: *mut *mut c_void,
) -> vk::Result {
    let map = &*map_info;
    map_memory(device, map.memory, map.offset, map.size, map.flags, output)
}

unsafe extern "system" fn unmap_memory2(
    device: vk::Device,
    unmap_info: *const vk::MemoryUnmapInfoKHR,
) -> vk::Result {
    unmap_memory(device, (*unmap_info).memory);
    vk::Result::SUCCESS
}

unsafe extern "system" fn unmap_memory(device: vk::Device, memory: vk::DeviceMemory) {
    with_overrides(|overrides| overrides.mappings.remove(&memory));
    if let Some(unmap) = cached_host_call!(c"vkUnmapMemory", vk::PFN_vkUnmapMemory) {
        unmap(device, memory);
    }
}

unsafe extern "system" fn free_memory(
    device: vk::Device,
    memory: vk::DeviceMemory,
    allocator: *const vk::AllocationCallbacks,
) {
    with_overrides(|overrides| overrides.mappings.remove(&memory));
    if let Some(free) = cached_host_call!(c"vkFreeMemory", vk::PFN_vkFreeMemory) {
        free(device, memory, allocator);
    }
}

unsafe extern "system" fn bind_buffer(
    device: vk::Device,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    offset: u64,
) -> vk::Result {
    let Some(bind) = cached_host_call!(c"vkBindBufferMemory", vk::PFN_vkBindBufferMemory) else {
        return MISSING;
    };
    with_overrides(|overrides| overrides.buffers.insert(buffer, (memory, offset)));
    bind(device, buffer, memory, offset)
}

unsafe extern "system" fn bind_buffers2(
    device: vk::Device,
    count: u32,
    infos: *const vk::BindBufferMemoryInfo,
) -> vk::Result {
    let bind = cached_host_call!(c"vkBindBufferMemory2", vk::PFN_vkBindBufferMemory2)
        .or_else(|| cached_host_call!(c"vkBindBufferMemory2KHR", vk::PFN_vkBindBufferMemory2));
    let Some(bind) = bind else { return MISSING };
    with_overrides(|overrides| {
        for index in 0..count as usize {
            let info = &*infos.add(index);
            let place = (info.memory, info.memory_offset);
            overrides.buffers.insert(info.buffer, place);
        }
    });
    bind(device, count, infos)
}

unsafe extern "system" fn destroy_buffer(
    device: vk::Device,
    buffer: vk::Buffer,
    allocator: *const vk::AllocationCallbacks,
) {
    with_overrides(|overrides| overrides.buffers.remove(&buffer));
    if let Some(destroy) = cached_host_call!(c"vkDestroyBuffer", vk::PFN_vkDestroyBuffer) {
        destroy(device, buffer, allocator);
    }
}

pub(super) fn device_adapter(name: &CStr) -> Option<usize> {
    let function = match name.to_bytes() {
        b"vkMapMemory" => map_memory as *const (),
        b"vkMapMemory2KHR" => map_memory2 as *const (),
        b"vkUnmapMemory2KHR" => unmap_memory2 as *const (),
        b"vkUnmapMemory" => unmap_memory as *const (),
        b"vkFreeMemory" => free_memory as *const (),
        b"vkBindBufferMemory" => bind_buffer as *const (),
        b"vkBindBufferMemory2" | b"vkBindBufferMemory2KHR" => bind_buffers2 as *const (),
        b"vkDestroyBuffer" => destroy_buffer as *const (),
        _ => return None,
    };
    overrides()?;
    Some(function as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32) -> Picture {
        let pixels = (0..width * height * 4).map(|value| (value * 7) as u8);
        Picture {
            width,
            height,
            pixels: pixels.collect(),
        }
    }

    #[test]
    fn names_carry_the_hash_and_size() {
        // The published FNV-1a value for "foobar".
        assert_eq!(hash(b"foobar".iter().copied()), 0x8594_4171_f739_67e8);
        assert_eq!(file_name(0xab, 64, 32), "00000000000000ab_64x32.png");
        assert_eq!(
            parse_name("00000000000000ab_64x32.png"),
            Some((0xab, 64, 32))
        );
        for bad in ["ab_64x32.png", "00000000000000ab.png", "cat.png", ""] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn pictures_shrink_by_averaging_and_grow_by_repeating() {
        let source = Picture {
            width: 2,
            height: 2,
            pixels: [[0; 4], [100; 4], [100; 4], [200; 4]].concat(),
        };
        let mut small = [0; 4];
        source.resample(1, 1, 4, &mut small);
        assert_eq!(small, [100; 4]);
        // Rows with room at the end.
        let mut large = [9; 80];
        source.resample(4, 4, 20, &mut large);
        assert_eq!(
            large[..20],
            [[0; 8], [100; 8]].concat()[..]
                .iter()
                .chain(&[9; 4])
                .copied()
                .collect::<Vec<u8>>()[..]
        );
        assert_eq!(large[72..76], [200; 4]);
    }

    #[test]
    fn a_folder_replaces_and_saves() {
        let folder = std::env::temp_dir().join(format!("tophat-textures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        assert!(Overrides::new(&folder, true, false).is_none());
        write_png(&folder.join(file_name(5, 8, 4)), &picture(3, 2)).unwrap();
        std::fs::write(folder.join(file_name(6, 8, 4)), "not a picture").unwrap();
        std::fs::write(folder.join("cat.png"), "").unwrap();
        assert!(Overrides::new(&folder, false, false).is_none());

        let mut overrides = Overrides::new(&folder, true, true).unwrap();
        assert_eq!(overrides.files.len(), 2);
        assert_eq!(*overrides.find(5).unwrap(), picture(3, 2));
        assert!(overrides.find(6).is_none() && overrides.find(7).is_none());
        let file = overrides.save_as(7, 4, 4).unwrap();
        assert!(overrides.save_as(7, 4, 4).is_none());
        write_png(&file, &picture(4, 4)).unwrap();
        // The next launch does not save it again.
        let mut overrides = Overrides::new(&folder, false, true).unwrap();
        assert!(overrides.may_use(1, 1) && overrides.save_as(7, 4, 4).is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_mapped_bytes_are_read() {
        use vk::Handle;
        let data = [1_u8, 2, 3, 4, 5, 6, 7, 8];
        let (buffer, memory) = (vk::Buffer::from_raw(1), vk::DeviceMemory::from_raw(2));
        let mut overrides = Overrides::default();
        overrides.buffers.insert(buffer, (memory, 100));
        assert!(unsafe { overrides.bytes(buffer, 0, 4) }.is_none());
        let mapping = Mapping {
            address: data.as_ptr() as usize,
            offset: 98,
            end: 106,
        };
        overrides.mappings.insert(memory, mapping);
        assert_eq!(unsafe { overrides.bytes(buffer, 1, 4) }, Some(&data[3..6]));
        assert!(unsafe { overrides.bytes(buffer, 1, 7) }.is_none());
    }
}
