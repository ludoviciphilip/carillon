//! Dispositivos de áudio virtuais: microfones e saídas que não são placas de som (o
//! celular pela rede local). Aparecem nas listas de dispositivos como qualquer outro.
//!
//! Entrada: quem fornece empurra PCM 48 kHz mono em [`VirtualInput::push`]; o motor
//! puxa no ritmo que chega. Saída: o motor empurra 20 ms a cada 20 ms; quem consome
//! (o servidor do celular) tira com [`VirtualOutput::take`].

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use parking_lot::Mutex;

use crate::RATE;

#[derive(Default)]
pub struct VirtualInput {
    q: Mutex<VecDeque<f32>>,
    /// Alguém está mandando som agora (o celular conectado com o microfone ligado).
    pub live: AtomicBool,
    /// O motor de voz está usando este microfone.
    pub in_use: AtomicBool,
}

impl VirtualInput {
    pub fn push(&self, s: &[f32]) {
        let mut q = self.q.lock();
        q.extend(s.iter().copied());
        // mais de 300 ms acumulado = atraso; joga fora o mais velho
        let excess = q.len().saturating_sub(RATE as usize * 3 / 10);
        q.drain(..excess);
    }

    pub(crate) fn drain_into(&self, out: &mut Vec<f32>) {
        out.extend(self.q.lock().drain(..));
    }
}

#[derive(Default)]
pub struct VirtualOutput {
    q: Mutex<VecDeque<f32>>,
    /// Sons avulsos (sinos) misturados por cima do que o motor manda.
    extra: Mutex<VecDeque<f32>>,
    /// Há alguém ouvindo (senão o motor nem guarda).
    pub listening: AtomicBool,
    /// O motor de voz está tocando nesta saída.
    pub in_use: AtomicBool,
}

impl VirtualOutput {
    pub(crate) fn push(&self, s: &[f32]) {
        if !self.listening.load(Ordering::Relaxed) {
            return;
        }
        let mut q = self.q.lock();
        q.extend(s.iter().copied());
        let excess = q.len().saturating_sub(RATE as usize / 2);
        q.drain(..excess);
    }

    /// Som avulso (sino): misturado ao que estiver tocando.
    pub(crate) fn push_extra(&self, s: &[f32]) {
        if self.listening.load(Ordering::Relaxed) {
            self.extra.lock().extend(s.iter().copied());
        }
    }

    /// Tudo que saiu desde a última chamada (chame a cada ~20 ms).
    pub fn take(&self) -> Vec<f32> {
        let mut out: Vec<f32> = self.q.lock().drain(..).collect();
        let mut extra = self.extra.lock();
        if extra.is_empty() {
            return out;
        }
        // sem motor tocando, o sino sai sozinho no mesmo ritmo (20 ms por vez)
        if !self.in_use.load(Ordering::Relaxed) && out.len() < 960 {
            out.resize(960, 0.0);
        }
        for o in out.iter_mut() {
            match extra.pop_front() {
                Some(s) => *o += s,
                None => break,
            }
        }
        out
    }
}

static INPUTS: Mutex<Vec<(String, Arc<VirtualInput>)>> = Mutex::new(Vec::new());
static OUTPUTS: Mutex<Vec<(String, Arc<VirtualOutput>)>> = Mutex::new(Vec::new());

pub fn register_input(name: &str) -> Arc<VirtualInput> {
    let mut l = INPUTS.lock();
    if let Some((_, d)) = l.iter().find(|(n, _)| n == name) {
        return d.clone();
    }
    let d = Arc::new(VirtualInput::default());
    l.push((name.into(), d.clone()));
    d
}

pub fn register_output(name: &str) -> Arc<VirtualOutput> {
    let mut l = OUTPUTS.lock();
    if let Some((_, d)) = l.iter().find(|(n, _)| n == name) {
        return d.clone();
    }
    let d = Arc::new(VirtualOutput::default());
    l.push((name.into(), d.clone()));
    d
}

pub fn unregister(name: &str) {
    INPUTS.lock().retain(|(n, _)| n != name);
    OUTPUTS.lock().retain(|(n, _)| n != name);
}

pub(crate) fn input(name: &str) -> Option<Arc<VirtualInput>> {
    INPUTS.lock().iter().find(|(n, _)| n == name).map(|x| x.1.clone())
}

pub(crate) fn output(name: &str) -> Option<Arc<VirtualOutput>> {
    OUTPUTS.lock().iter().find(|(n, _)| n == name).map(|x| x.1.clone())
}

pub(crate) fn input_names() -> Vec<String> {
    INPUTS.lock().iter().map(|x| x.0.clone()).collect()
}

pub(crate) fn output_names() -> Vec<String> {
    OUTPUTS.lock().iter().map(|x| x.0.clone()).collect()
}
