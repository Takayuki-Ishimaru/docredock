use crate::Error;
use hayro::{
    hayro_interpret::InterpreterSettings, hayro_syntax::Pdf, vello_cpu::color::palette::css::WHITE,
    PixmapSettings, RenderCache, RenderSettings,
};
use std::panic::{catch_unwind, AssertUnwindSafe};

const MAX_PIXELS: u64 = 24_000_000;
const MAX_PNG_BYTES: usize = 32 * 1024 * 1024;

pub(crate) struct RasterDocument(Pdf);

impl RasterDocument {
    pub(crate) fn open(bytes: Vec<u8>) -> Result<Self, Error> {
        let count = crate::ocr::inspect_raster_pdf(&bytes)?;
        let pdf = catch_unwind(|| Pdf::new(bytes))
            .map_err(|_| Error::Unsupported("The PDF raster parser stopped unexpectedly."))?
            .map_err(|error| {
                Error::InvalidDocument(format!("PDF raster parser: {error:?}").into())
            })?;
        if pdf.pages().len() != count {
            return Err(Error::Unsupported(
                "PDF page counts differ between parsers.",
            ));
        }
        Ok(Self(pdf))
    }

    pub(crate) fn page_count(&self) -> usize {
        self.0.pages().len()
    }

    pub(crate) fn page_png(&self, page: usize, dpi: u16) -> Result<Vec<u8>, Error> {
        let page = page
            .checked_sub(1)
            .and_then(|page| self.0.pages().get(page))
            .ok_or(Error::InvalidInput("PDF page number is out of range."))?;
        let (width, height) = page.render_dimensions();
        let scale = (f32::from(dpi) / 72.0).min(2400.0 / width.max(height));
        let width = (width * scale).ceil();
        let height = (height * scale).ceil();
        let allowed = 1.0..=f32::from(u16::MAX);
        if !allowed.contains(&width)
            || !allowed.contains(&height)
            || (width as u64) * (height as u64) > MAX_PIXELS
        {
            return Err(Error::Unsupported(
                "The PDF page exceeds the raster size limit.",
            ));
        }
        let png = catch_unwind(AssertUnwindSafe(|| {
            hayro::render(
                page,
                &RenderCache::new(),
                &InterpreterSettings::default(),
                &RenderSettings::default(),
                &PixmapSettings {
                    x_scale: scale,
                    y_scale: scale,
                    bg_color: WHITE,
                },
            )
            .into_png()
        }))
        .map_err(|_| Error::Unsupported("The PDF raster renderer stopped unexpectedly."))?
        .map_err(|error| {
            Error::InvalidDocument(format!("PDF raster encoding: {error:?}").into())
        })?;
        if png.len() > MAX_PNG_BYTES {
            return Err(Error::Unsupported(
                "The rendered PDF page exceeds the PNG size limit.",
            ));
        }
        Ok(png)
    }
}
