//! The setup window: winit for the window and input, softbuffer for the pixels,
//! `raster` in between. Remote desktops and VMs often have no graphics adapter.

use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{ViewportBuilder, ViewportCommand, ViewportEvent, ViewportId, ViewportInfo};
use egui_winit::ActionRequested;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalPosition;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

use crate::raster::{self, Canvas, Painter};

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

struct Open {
    window: Rc<Window>,
    surface: Surface,
    input: egui_winit::State,
    info: ViewportInfo,
    painter: Painter,
}

struct Host<F> {
    ctx: egui::Context,
    viewport: ViewportBuilder,
    ui: F,
    open: Option<Open>,
    repaint_at: Option<Instant>,
    failed: Option<String>,
}

/// Shows the window until it closes. `ui` draws one frame.
pub fn run(
    ctx: egui::Context,
    viewport: ViewportBuilder,
    ui: impl FnMut(&mut egui::Ui),
) -> Result<(), String> {
    let event_loop = EventLoop::<Duration>::with_user_event()
        .build()
        .map_err(|e| e.to_string())?;
    // egui asks for repaints from other threads too (the installation runs on one).
    let proxy = Mutex::new(event_loop.create_proxy());
    ctx.set_request_repaint_callback(move |info| {
        let _ = proxy.lock().map(|p| p.send_event(info.delay));
    });
    let mut host = Host {
        ctx,
        viewport: viewport.with_visible(false),
        ui,
        open: None,
        repaint_at: None,
        failed: None,
    };
    event_loop.run_app(&mut host).map_err(|e| e.to_string())?;
    host.failed.map_or(Ok(()), Err)
}

impl<F: FnMut(&mut egui::Ui)> Host<F> {
    fn open(&self, event_loop: &ActiveEventLoop) -> Result<Open, String> {
        let window = egui_winit::create_window(&self.ctx, event_loop, &self.viewport)
            .map_err(|e| e.to_string())?;
        let window = Rc::new(window);
        if let Some(monitor) = window.current_monitor() {
            let (m, size, own) = (monitor.position(), monitor.size(), window.outer_size());
            window.set_outer_position(PhysicalPosition::new(
                m.x + (size.width as i32 - own.width as i32) / 2,
                m.y + (size.height as i32 - own.height as i32) / 2,
            ));
        }
        window.set_visible(true);
        let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
        let surface = Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
        let input = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            event_loop,
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &self.ctx, &window, true);
        Ok(Open {
            window,
            surface,
            input,
            info,
            painter: Painter::default(),
        })
    }

    /// Runs the screens once and paints them. Returns whether the window should close.
    fn frame(&mut self) -> Result<bool, String> {
        let Some(open) = &mut self.open else {
            return Ok(false);
        };
        let window = open.window.clone();
        egui_winit::update_viewport_info(&mut open.info, &self.ctx, &window, false);
        let mut input = open.input.take_egui_input(&window);
        input.viewports = std::iter::once((ViewportId::ROOT, open.info.clone())).collect();
        let close_requested = input.viewport().close_requested();
        open.info.events.clear();

        let mut output = self.ctx.run_ui(input, |ui| (self.ui)(ui));
        open.input
            .handle_platform_output(&window, output.platform_output);
        let (commands, repaint_delay) = output
            .viewport_output
            .remove(&ViewportId::ROOT)
            .map_or((Vec::new(), Duration::MAX), |v| {
                (v.commands, v.repaint_delay)
            });
        let cancelled = commands.contains(&ViewportCommand::CancelClose);
        let mut actions = Vec::new();
        egui_winit::process_viewport_commands(
            &self.ctx,
            &mut open.info,
            commands,
            &window,
            &mut actions,
        );
        if let Some(at) = Instant::now().checked_add(repaint_delay) {
            self.repaint_at = Some(self.repaint_at.map_or(at, |soon| soon.min(at)));
        }
        // A Close command arrives as an event for the next frame, which may cancel it.
        if open.info.events.contains(&ViewportEvent::Close) {
            window.request_redraw();
        }

        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let background = self.ctx.global_style().visuals.panel_fill;
        let size = window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            let ppp = output.pixels_per_point;
            open.painter
                .paint(None, background, ppp, &primitives, output.textures_delta);
            return Ok(close_requested && !cancelled);
        };
        open.surface.resize(w, h).map_err(|e| e.to_string())?;
        let mut buffer = open.surface.buffer_mut().map_err(|e| e.to_string())?;
        let mut canvas = Canvas {
            pixels: &mut buffer,
            width: size.width as usize,
            height: size.height as usize,
        };
        open.painter.paint(
            Some(&mut canvas),
            background,
            output.pixels_per_point,
            &primitives,
            output.textures_delta,
        );
        for action in actions {
            match action {
                ActionRequested::Screenshot(done) => {
                    done.complete(Arc::new(raster::image(&canvas)));
                }
                ActionRequested::Cut => open.input.egui_input_mut().events.push(egui::Event::Cut),
                ActionRequested::Copy => open.input.egui_input_mut().events.push(egui::Event::Copy),
                ActionRequested::Paste => {
                    if let Some(text) = open.input.clipboard_text() {
                        let text = text.replace("\r\n", "\n");
                        open.input
                            .egui_input_mut()
                            .events
                            .push(egui::Event::Paste(text));
                    }
                }
                ActionRequested::PaintWhileHidden => {}
            }
        }
        buffer.present().map_err(|e| e.to_string())?;
        Ok(close_requested && !cancelled)
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, why: String) {
        self.failed = Some(why);
        event_loop.exit();
    }
}

impl<F: FnMut(&mut egui::Ui)> ApplicationHandler<Duration> for Host<F> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.open.is_some() {
            return;
        }
        match self.open(event_loop) {
            Ok(open) => {
                open.window.request_redraw();
                self.open = Some(open);
            }
            Err(why) => self.fail(event_loop, why),
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, delay: Duration) {
        if let Some(at) = Instant::now().checked_add(delay) {
            self.repaint_at = Some(self.repaint_at.map_or(at, |soon| soon.min(at)));
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(open) = &mut self.open else {
            return;
        };
        match event {
            WindowEvent::RedrawRequested => match self.frame() {
                Ok(true) => event_loop.exit(),
                Ok(false) => {}
                Err(why) => self.fail(event_loop, why),
            },
            WindowEvent::CloseRequested => {
                open.info.events.push(ViewportEvent::Close);
                open.window.request_redraw();
            }
            event => {
                if open.input.on_window_event(&open.window, &event).repaint {
                    open.window.request_redraw();
                }
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let (Some(open), Some(at)) = (&self.open, self.repaint_at) else {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        };
        if at <= Instant::now() {
            self.repaint_at = None;
            open.window.request_redraw();
            event_loop.set_control_flow(ControlFlow::Wait);
        } else {
            event_loop.set_control_flow(ControlFlow::WaitUntil(at));
        }
    }
}
