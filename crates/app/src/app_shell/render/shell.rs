//! The shell frame: the onboarding root and `shell_root`. Moved out of `render.rs`.

use super::*;
use crate::app_shell::chrome::Zones;
use crate::app_shell::layout::PanelsUi;
use crate::hint::hint_card;
use crate::rail::rail;
use crate::status_bar::bar_height;
use crate::titlebar::{title_row, window_controls};
use ui_kit::ResizablePane;

impl AppShell {
    /// The first-run wizard, with our own window controls (the system titlebar is hidden).
    pub(super) fn onboarding_root(
        &self,
        ob: Entity<ui_onboarding::OnboardingView>,
        window: &Window,
    ) -> impl IntoElement + use<> {
        let theme = self.theme;
        let c = theme.colors;
        div()
            .id("onboarding-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(c.bg)
            .text_color(c.text)
            .font_family(theme.typography.ui_family)
            .child(
                title_row(&theme)
                    .child(div().flex_1())
                    .child(window_controls(&theme, window.is_maximized())),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(ob),
            )
    }

    /// The rail and the animated zone that holds it.
    fn shell_rail(&self, z: &Zones, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let rail_shell = cx.entity();
        let rail_content = div().relative().h_full().child(rail(
            &theme,
            self.rail_items(cx),
            move |action, anchor, window, cx| {
                rail_shell.update(cx, |s, cx| {
                    // A click on the rail opens an anchored menu to the right of its button.
                    s.run_rail_action_at(action, anchor, ui_kit::Side::Right, window, cx)
                });
            },
        ));
        self.zone(
            "zone-rail",
            true,
            Self::rail_w(&z.from),
            Self::rail_w(&z.l),
            rail_content,
        )
    }

    /// The centre column: title row, panes, dock and bottom host, wrapped in the sidebar host.
    fn shell_center(
        &self,
        z: &Zones,
        m: Metrics,
        infos: &[TabInfo],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = self.theme.colors;
        let l = &z.l;
        let left_visible = z.left_w > 0.0;
        let rsb_visible = z.rsb_w > 0.0;
        let right_visible = z.right_w > 0.0;

        // ---- center: title row + panes
        let title_row_el = (!l.zen).then(|| cached_titlebar(&self.chrome.titlebar));
        let panes = self.pane_area(infos, m, cx);
        let docked = self.with_dock(panes, window, cx);
        let main_content = self.main_area(docked, window, cx);
        let center_content = self.with_bottom_host(main_content, window, cx);
        // Zen: while the top bar is revealed the terminal is pushed down by its height, so the bar
        // never covers the first line (the push is instant and only lasts while it is shown).
        let zen_push = if l.zen
            && (self.drawer.reveal.top
                || self.layout_panel.is_some()
                || self.chrome.titlebar.read(cx).menu_open())
        {
            TITLEBAR_H
        } else {
            0.0
        };
        let center = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(c.bg)
            .children(title_row_el)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .mb(px(m.margin))
                    .ml(px(if left_visible { 0.0 } else { m.margin }))
                    .mr(px(if right_visible || rsb_visible {
                        0.0
                    } else {
                        m.margin
                    }))
                    .mt(px(if l.zen { m.margin + zen_push } else { 0.0 }))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .flex()
                            .child(center_content),
                    ),
            );
        self.with_sidebar_host(center.into_any_element(), window, cx)
    }

    /// The horizontal split over the docked zones (sidebar, centre, right panel, right sidebar).
    fn shell_body_split(
        &self,
        z: &Zones,
        center_el: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let l = &z.l;
        let m = Metrics::of(l.density);
        let collapsed = l.sidebar.width_px == COLLAPSED_SIDEBAR_W;
        let left_visible = z.left_w > 0.0;
        let rsb_visible = z.rsb_w > 0.0;
        let right_visible = z.right_w > 0.0;
        let resize_shell = cx.entity();

        // ---- body: rail, then the split over the docked zones
        let sidebar_left = l.sidebar.side != SidebarSide::Right;
        let body_w = (self.host.width - Self::rail_w(l)).max(1.0);
        let translucent = self.host.blurred;
        let m_margin = m.margin;
        let sb_min = f32::from(store::config::SIDEBAR_MIN_WIDTH);
        let sb_max = f32::from(store::config::SIDEBAR_MAX_WIDTH);
        // Role: 0 = sidebar, 1 = centre, 2 = right panel, 3 = right sidebar.
        let mut entries: Vec<(u8, AnyElement, f32, f32, f32)> = Vec::new();
        if left_visible && sidebar_left {
            let w = z.left_w;
            let (mn, mx) = if collapsed {
                (w, w)
            } else {
                (sb_min + m_margin, sb_max + m_margin)
            };
            entries.push((
                0,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(cached(&self.chrome.left))
                    .into_any_element(),
                w,
                mn,
                mx,
            ));
        }
        entries.push((1, center_el, 0.0, 120.0, f32::INFINITY));
        if right_visible {
            let w = (z.right_w - GUTTER).max(1.0);
            entries.push((
                2,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(self.right_card(window, z.controls_in_right, m, false, cx))
                    .into_any_element(),
                w,
                RIGHT_MIN_W + m_margin,
                RIGHT_MAX_W + m_margin,
            ));
        }
        if rsb_visible {
            let w = z.rsb_w;
            let (mn, mx) = if collapsed {
                (w, w)
            } else {
                (sb_min + m_margin, sb_max + m_margin)
            };
            entries.push((
                3,
                div()
                    .h_full()
                    .when(!translucent, |d| d.bg(c.bg))
                    .child(cached(&self.chrome.right))
                    .into_any_element(),
                w,
                mn,
                mx,
            ));
        }
        let handles_px = GUTTER * entries.len().saturating_sub(1) as f32;
        let available = (body_w - handles_px).max(1.0);
        let fixed: f32 = entries
            .iter()
            .filter(|(role, ..)| *role != 1)
            .map(|(_, _, w, ..)| *w)
            .sum();
        let center_w = (available - fixed).max(120.0);
        let roles: Vec<u8> = entries.iter().map(|(role, ..)| *role).collect();
        let mut ratios: Vec<f32> = Vec::with_capacity(entries.len());
        let mut built: Vec<ResizablePane> = Vec::with_capacity(entries.len());
        for (role, content, width, mn, mx) in entries {
            let w = if role == 1 { center_w } else { width };
            ratios.push((w / available).max(0.001));
            built.push(
                ResizablePane::new(content)
                    .min_ratio((mn / available).clamp(0.0, 1.0))
                    .max_ratio((mx / available).clamp(0.0, 1.0)),
            );
        }
        let on_body_resize = move |next: Vec<f32>, _: &mut Window, cx: &mut App| {
            resize_shell.update(cx, |s, cx| {
                s.apply_body_split(&next, &roles, sidebar_left, cx)
            });
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .child(
                ui_kit::Resizable::new("shell-body-split", &self.theme, ratios)
                    .direction(ui_kit::SplitDirection::Horizontal)
                    .panes(built)
                    .on_resize(on_body_resize),
            )
            .into_any_element()
    }

    pub(super) fn shell_root(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let c = theme.colors;
        let ty = theme.typography;
        let z = self.zones();
        let l = z.l.clone();
        let m = Metrics::of(l.density);
        let infos = self.infos(cx);
        let shell = cx.entity();

        // ---- rail (its buttons come from the panel registry)
        let rail_el = self.shell_rail(&z, cx);

        // ---- center: title row + panes
        let center_el = self.shell_center(&z, m, &infos, window, cx);

        // ---- body: rail, then the split over the docked zones
        let body_split = self.shell_body_split(&z, center_el, window, cx);

        // ---- bottom bar (its mode follows the layout: see `sync_chrome`)
        let status_el = (bar_height(l.bottom_bar) > 0.0 || bar_height(z.from.bottom_bar) > 0.0)
            .then(|| {
                self.zone(
                    "zone-status",
                    false,
                    bar_height(z.from.bottom_bar),
                    bar_height(l.bottom_bar),
                    self.status.clone(),
                )
            });

        // ---- zen reveal overlays, drawers
        let zen_overlays = l.zen.then(|| self.zen_overlays(cx));
        let drawers = self.drawers(window, m, cx);

        let mut body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_row();
        body = body.child(div().h_full().bg(c.bg).child(rail_el));
        body = body.child(body_split);
        body = body.children(drawers);
        let panels_picker = cx.try_global::<PanelsUi>().map(|ui| ui.panel.clone());
        let move_menu = self.panel_move_menu(window, cx);

        let mut key_context = String::from("AppShell");
        if self.prompts.confirm_close.is_some()
            || self.prompts.confirm_many.is_some()
            || self.prompts.restore.is_some()
            || self.prompts.apply.is_some()
        {
            key_context.push_str(" CloseConfirm");
        }
        if self.drawer.open.is_some() {
            key_context.push_str(" Drawer");
        }
        let confirm = self
            .prompts
            .confirm_close
            .as_ref()
            .map(|(_, why)| why.clone());
        let hint_el = self.prompts.hint.clone().map(|h| {
            let (a, b) = (shell.clone(), shell.clone());
            hint_card(
                &theme,
                &h,
                bar_height(l.bottom_bar) + m.margin + 8.0,
                move |action, window, cx| {
                    a.update(cx, |s, cx| s.run_hint_action(action, window, cx))
                },
                move |_, cx| b.update(cx, |s, cx| s.dismiss_hint(cx)),
            )
        });
        let overlay_bottom = bar_height(l.bottom_bar) + m.margin + 8.0;
        let update_el = self.update_card(
            // above the hint when both show
            overlay_bottom
                + if self.prompts.hint.is_some() {
                    52.0
                } else {
                    0.0
                },
            cx,
        );
        let approvals_el = self.approval_overlay(overlay_bottom, cx);
        let whats_new_el = self.whats_new_overlay(cx);
        let frame_stats = cx
            .try_global::<Services>()
            .and_then(|s| s.doctor())
            .map(|d| d.read(cx).frame_stats());
        div()
            .id("app-shell")
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .when(!self.host.blurred, |d| d.bg(c.bg))
            .text_color(c.text)
            .font_family(ty.ui_family)
            .key_context(key_context.as_str())
            .on_action(cx.listener(Self::toggle_theme))
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| this.open_new_tab_menu(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewTerminalTab, window, cx| this.new_tab_here(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(id) = this.active_id() {
                    this.request_close(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.mru_step(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.mru_step(-1, window, cx)))
            .on_action(
                cx.listener(|this, _: &NextTabInOrder, window, cx| this.cycle_tab(1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PrevTabInOrder, window, cx| this.cycle_tab(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &PinTab, _, cx| this.pin_active(cx)))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Others, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToRight, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseProjectTabs, window, cx| {
                this.close_scope_of_active(crate::tab_state::CloseScope::Project, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowAllTabs, window, cx| this.show_all_tabs(window, cx)),
            )
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, _| {
                // Ctrl came up: the Ctrl+Tab walk is over.
                if !e.modifiers.control {
                    this.end_mru_walk();
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleLayoutPanel, window, cx| {
                this.toggle_layout_panel(window, cx)
            }))
            .on_action(cx.listener(|this, _: &TogglePanelsPanel, window, cx| {
                this.toggle_panels_picker(window, cx)
            }))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _| window.toggle_fullscreen()))
            .on_action(cx.listener(|this, _: &NextAttention, _, cx| this.next_attention(cx)))
            .on_action(
                cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar_collapsed(cx)),
            )
            .on_action(cx.listener(|this, _: &FocusSidebar, window, cx| {
                this.focus_zone(Zone::Sidebar, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusTerminal, window, cx| {
                this.focus_zone(Zone::Main, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextZone, window, cx| this.cycle_zone(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PrevZone, window, cx| this.cycle_zone(-1, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ui_palette::TogglePalette, window, cx| {
                    this.toggle_palette(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleHistory, window, cx| {
                this.toggle_history_browser(window, cx)
            }))
            .on_action(cx.listener(|this, _: &CancelOverlay, _, cx| this.close_overlay(cx)))
            .on_action(cx.listener(|this, _: &ConfirmClose, window, cx| {
                if let Some((id, _)) = this.prompts.confirm_close.clone() {
                    this.close_tab(id, window, cx);
                } else if this.prompts.confirm_many.is_some() {
                    this.confirm_many_accept(window, cx);
                } else if this.prompts.restore.is_some() {
                    this.confirm_restore(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelClose, _, cx| {
                this.prompts.confirm_close = None;
                this.prompts.confirm_many = None;
                this.prompts.restore = None;
                this.prompts.apply = None;
                this.refresh(cx);
            }))
            .on_action(cx.listener(|this, _: &Jump1, w, cx| this.jump_tab(0, w, cx)))
            .on_action(cx.listener(|this, _: &Jump2, w, cx| this.jump_tab(1, w, cx)))
            .on_action(cx.listener(|this, _: &Jump3, w, cx| this.jump_tab(2, w, cx)))
            .on_action(cx.listener(|this, _: &Jump4, w, cx| this.jump_tab(3, w, cx)))
            .on_action(cx.listener(|this, _: &Jump5, w, cx| this.jump_tab(4, w, cx)))
            .on_action(cx.listener(|this, _: &Jump6, w, cx| this.jump_tab(5, w, cx)))
            .on_action(cx.listener(|this, _: &Jump7, w, cx| this.jump_tab(6, w, cx)))
            .on_action(cx.listener(|this, _: &Jump8, w, cx| this.jump_tab(7, w, cx)))
            .on_action(cx.listener(|this, _: &Jump9, w, cx| this.jump_tab(8, w, cx)))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| this.on_mouse_move(e, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.end_drag(cx)),
            )
            .child(ui_doctor::frame_begin())
            .child(body)
            .children(status_el.map(|s| div().w_full().bg(c.bg).child(s)))
            .children(zen_overlays)
            .children(hint_el)
            .children(update_el)
            .children(approvals_el)
            .children(confirm.map(|why| self.confirm_overlay(&why, cx)))
            .children(
                self.prompts
                    .confirm_many
                    .as_ref()
                    .map(|c| self.confirm_many_overlay(c, cx)),
            )
            .children(
                self.prompts
                    .restore
                    .as_ref()
                    .map(|r| self.restore_overlay(r, cx)),
            )
            .children(
                self.prompts
                    .apply
                    .as_ref()
                    .map(|p| self.apply_overlay(p, cx)),
            )
            .children(
                self.prompts
                    .new_tab_menu
                    .then(|| self.new_tab_menu_el(window, cx)),
            )
            .children(self.project_overlays(window, cx))
            .children(self.dronte_overlays(cx))
            .children(self.eco_overlays(cx))
            .children(whats_new_el)
            .children(
                self.sched
                    .dialog
                    .as_ref()
                    .map(|d| self.schedule_overlay(d, cx)),
            )
            .children(self.sched.list.then(|| self.schedule_list_overlay(cx)))
            .children(
                self.prompts
                    .account
                    .as_ref()
                    .map(|d| self.account_overlay(d, cx)),
            )
            // The palette and the history search are the last children: absolute full-window
            // overlays (nothing while closed).
            .child(self.history_browser.clone())
            .child(self.palette.clone())
            .children(panels_picker)
            .children(move_menu)
            // Opt-in performance HUD (bottom-right): nothing at all while disabled.
            .children(
                frame_stats
                    .as_ref()
                    .and_then(|s| ui_doctor::perf::hud(&theme, s, self.config.debug.perf_hud)),
            )
            .children(frame_stats.map(ui_doctor::frame_end))
            .into_any_element()
    }
}
