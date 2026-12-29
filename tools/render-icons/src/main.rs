//! Renders the icon drawings to PNG: detailed ones at 256 px, simplified ones (`-s`) at 96 px.
use resvg::{tiny_skia, usvg};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let (Some(from), Some(to)) = (args.next(), args.next()) else {
        return Err("usage: render-icons <svg folder> <png folder>".into());
    };
    std::fs::create_dir_all(&to)?;
    for item in std::fs::read_dir(from)? {
        let path = item?.path();
        let Some(name) = path.file_stem().and_then(|n| n.to_str()) else { continue };
        let tree = usvg::Tree::from_data(&std::fs::read(&path)?, &usvg::Options::default(), &usvg::Resolvers::default())?;
        let px = if name.ends_with("-s") { 96 } else { 256 };
        let mut image = tiny_skia::Pixmap::new(px, px).ok_or("size")?;
        let scale = px as f32 / tree.size().width();
        resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut image.as_mut());
        image.save_png(to.join(name).with_extension("png"))?;
    }
    Ok(())
}
