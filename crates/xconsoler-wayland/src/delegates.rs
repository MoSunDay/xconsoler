//! Declarative Wayland protocol `Dispatch` delegate macros for `wp_viewporter`,
//! `ext_background_effect_v1`, and `wl_region`.

/// Implement empty `Dispatch<WpViewporter, ()>` and `Dispatch<WpViewport, ()>`
/// for a Wayland client state type `$ty`.
#[macro_export]
macro_rules! delegate_viewporter {
    ($ty:ty) => {
        impl ::wayland_client::Dispatch<
            ::wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter,
            (),
        > for $ty
        {
            fn event(
                _state: &mut Self,
                _proxy: &::wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter,
                _event: ::wayland_protocols::wp::viewporter::client::wp_viewporter::Event,
                _data: &(),
                _conn: &::wayland_client::Connection,
                _qh: &::wayland_client::QueueHandle<Self>,
            ) {
            }
        }

        impl ::wayland_client::Dispatch<
            ::wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport,
            (),
        > for $ty
        {
            fn event(
                _state: &mut Self,
                _proxy: &::wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport,
                _event: ::wayland_protocols::wp::viewporter::client::wp_viewport::Event,
                _data: &(),
                _conn: &::wayland_client::Connection,
                _qh: &::wayland_client::QueueHandle<Self>,
            ) {
            }
        }
    };
}

/// Implement empty `Dispatch` handlers for `ext_background_effect_v1` and
/// `wl_region` on Wayland client state `$ty`.
#[macro_export]
macro_rules! delegate_background_effect {
    ($ty:ty) => {
        impl ::wayland_client::Dispatch<
            ::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
            (),
        > for $ty {
            fn event(
                _state: &mut Self,
                _proxy: &::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
                _event: ::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::Event,
                _data: &(),
                _conn: &::wayland_client::Connection,
                _qh: &::wayland_client::QueueHandle<Self>,
            ) {}
        }

        impl ::wayland_client::Dispatch<
            ::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
            (),
        > for $ty {
            fn event(
                _state: &mut Self,
                _proxy: &::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
                _event: ::wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::Event,
                _data: &(),
                _conn: &::wayland_client::Connection,
                _qh: &::wayland_client::QueueHandle<Self>,
            ) {}
        }

        impl ::wayland_client::Dispatch<::wayland_client::protocol::wl_region::WlRegion, ()> for $ty {
            fn event(
                _state: &mut Self,
                _proxy: &::wayland_client::protocol::wl_region::WlRegion,
                _event: ::wayland_client::protocol::wl_region::Event,
                _data: &(),
                _conn: &::wayland_client::Connection,
                _qh: &::wayland_client::QueueHandle<Self>,
            ) {}
        }
    };
}
