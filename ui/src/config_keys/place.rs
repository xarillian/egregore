//! Where the Config page has the keys drawn. A mod that draws `keys_page()` gets an empty element. The window draws the keys
//! over it, outside every mod, because a mod's element hears each key that is typed inside it.
use gpui::*;
use herdr_shell::{
    COMPONENT_REGISTRY_API_VERSION, ComponentDescriptor, ComponentMaterializer, ComponentPayload, ComponentRegistry,
    ConstructorDescriptor, FrozenComponentRegistry, MaterializeRequest, RegistryError,
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    sync::Arc,
};

/// The module that mods import `keys_page` from. The runtime looks here first, so the name `egregore` would hide the mod
/// API.
const MODULE: &str = "egregore-ui";

/// Lives as long as the place is on screen, and says so when it leaves.
struct Shown(async_channel::Sender<()>);

impl Drop for Shown {
    fn drop(&mut self) {
        // A full channel has said it already, and a closed one has no window left to tell.
        self.0.try_send(()).ok();
    }
}

/// Where the keys go, in window coordinates.
#[derive(Clone)]
pub(crate) struct Spot {
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) clip: ContentMask<Pixels>,
}

struct Reserved {
    height: Pixels,
    spot: Option<(Spot, Weak<Shown>)>,
    left: (async_channel::Sender<()>, async_channel::Receiver<()>),
}

thread_local! {
    static RESERVED: RefCell<Reserved> =
        RefCell::new(Reserved { height: px(0.0), spot: None, left: async_channel::bounded(1) });
}

/// Returns where the place is, or `None` while no mod shows it. A mod that did not change is not drawn again, and its
/// place stays.
pub(crate) fn spot() -> Option<Spot> {
    RESERVED.with_borrow(|reserved| {
        let (spot, shown) = reserved.spot.as_ref()?;
        shown.upgrade().map(|_| spot.clone())
    })
}

/// Has the place keep `height` free from its next draw on. Returns whether that is another height than before.
pub(crate) fn reserve(height: Pixels) -> bool {
    RESERVED.with_borrow_mut(|reserved| std::mem::replace(&mut reserved.height, height) != height)
}

/// Gets a message each time the place leaves the screen.
pub(crate) fn left() -> async_channel::Receiver<()> {
    RESERVED.with_borrow(|reserved| reserved.left.1.clone())
}

struct Place(ElementId);

impl Element for Place {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.0.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = RESERVED.with_borrow(|reserved| reserved.height).into();
        style.flex_shrink = 0.0;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        _: &mut App,
    ) {
        let Some(id) = id else { return };
        let spot = Spot { bounds, clip: window.content_mask() };
        window.with_element_state(id, |shown: Option<Rc<Shown>>, _| {
            let shown = RESERVED.with_borrow_mut(|reserved| {
                let shown = shown.unwrap_or_else(|| Rc::new(Shown(reserved.left.0.clone())));
                reserved.spot = Some((spot, Rc::downgrade(&shown)));
                shown
            });
            ((), shown)
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

struct PlaceMaterializer;

impl ComponentMaterializer for PlaceMaterializer {
    fn materialize(&self, request: MaterializeRequest<'_>) -> herdr_shell::anyhow::Result<AnyElement> {
        let place = Place(request.element_id().clone());
        request.finish(div().w_full().child(place))
    }
}

fn keys_page() -> Result<FrozenComponentRegistry, RegistryError> {
    let mut registry = ComponentRegistry::new(COMPONENT_REGISTRY_API_VERSION, MODULE)?;
    let constructor = ConstructorDescriptor::new("keys_page", Vec::new(), |_| Ok(ComponentPayload::new(())));
    registry.register(
        ComponentDescriptor::new("KeysPage", Arc::new(PlaceMaterializer))
            .with_constructors(vec![constructor])
            .with_documentation(
                "The keys that egregore uses, which the window draws here itself. A mod gives it nothing and learns \
                 nothing from it.",
            ),
    )?;
    registry.freeze()
}

/// Returns the components that the window gives mods.
pub(crate) fn components() -> FrozenComponentRegistry {
    keys_page().unwrap_or_else(|error| {
        tracing::error!("the Keys page cannot be drawn: {error}");
        FrozenComponentRegistry::default()
    })
}
