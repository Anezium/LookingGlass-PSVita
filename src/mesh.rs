//! Geometry and its material recipe have independent ownership from GPU images.
use macroquad::prelude::{Texture2D, Vertex};
use std::rc::Rc;
pub(crate) struct MeshData {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u16>,
    pub texture: Option<Texture2D>,
    /// Identity of the upload that would exist with texture sharing disabled.
    pub upload_identity: Option<u64>,
    pub surface: Option<Rc<crate::render_fx::Surface>>,
}
/// A proof may only be minted by copying both geometry arrays from a skeletal source.
pub(crate) struct Mesh {
    data: MeshData,
    #[cfg(feature = "vita_renderer")]
    topology: Option<std::sync::Weak<crate::skeletal::SkinSurface>>,
}

impl Mesh {
    pub(crate) fn new(data: MeshData) -> Self {
        Self { data, #[cfg(feature = "vita_renderer")] topology: None }
    }

    pub(crate) fn from_skin(source: &crate::skeletal::Surface, texture: Option<Texture2D>,
        upload_identity: Option<u64>, surface: Option<Rc<crate::render_fx::Surface>>) -> Self {
        let mut mesh = Self::new(MeshData { vertices: source.bind_vertices.clone(),
            indices: source.indices.clone(), texture, upload_identity, surface });
        #[cfg(feature = "vita_renderer")]
        if crate::render::vita_renderer::config().actor_cpu_fast {
            mesh.topology = Some(source.topology_token());
        }
        mesh
    }

    pub(crate) fn into_data(self) -> MeshData { self.data }

    #[cfg(feature = "vita_renderer")]
    pub(crate) fn has_skin_topology(&self, source: &crate::skeletal::Surface) -> bool {
        // The weak reference holds the source allocation address even after its data drops.
        self.topology.as_ref().is_some_and(|proof| source.matches_topology_token(proof))
    }
}
impl std::ops::Deref for Mesh {
    type Target = MeshData;
    fn deref(&self) -> &MeshData { &self.data }
}
impl std::ops::DerefMut for Mesh {
    fn deref_mut(&mut self) -> &mut MeshData {
        // Invalidate before any write, including a one-bit UV edit or a Vec length change.
        #[cfg(feature = "vita_renderer")]
        { self.topology = None; }
        &mut self.data
    }
}
/// Same submission as macroquad::models::draw_mesh, without copying geometry.
pub(crate) fn draw_mesh(mesh: &Mesh) {
    let gl = unsafe { macroquad::window::get_internal_gl() };
    gl.quad_gl.texture(mesh.texture.as_ref());
    gl.quad_gl.draw_mode(macroquad::prelude::DrawMode::Triangles);
    gl.quad_gl.geometry(&mesh.vertices, &mesh.indices);
}
