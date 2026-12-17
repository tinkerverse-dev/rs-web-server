use std::sync::{mpsc, Arc, Mutex};
use std::thread;

type Job = Box<dyn FnOnce() + Send + 'static>;

enum Message {
    Run(Job),
    Terminate,
}

/// Bounded worker thread pool for handling concurrent client sockets.
pub struct ThreadPool {
    workers: Vec<Option<thread::JoinHandle<()>>>,
    sender: mpsc::Sender<Message>,
}

impl ThreadPool {
    pub fn new(size: usize) -> Self {
        let count = size.max(1);
        let (sender, receiver) = mpsc::channel::<Message>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut workers = Vec::with_capacity(count);

        for _ in 0..count {
            let rx = Arc::clone(&receiver);
            let handle = thread::spawn(move || loop {
                let msg = {
                    let guard = rx.lock().expect("worker mutex poisoned");
                    guard.recv()
                };
                match msg {
                    Ok(Message::Run(job)) => job(),
                    Ok(Message::Terminate) | Err(_) => break,
                }
            });
            workers.push(Some(handle));
        }

        Self { workers, sender }
    }

    pub fn execute<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let _ = self.sender.send(Message::Run(Box::new(f)));
    }
}

impl Drop for ThreadPool {
    fn drop(&mut self) {
        for _ in &self.workers {
            let _ = self.sender.send(Message::Terminate);
        }
        for handle in &mut self.workers {
            if let Some(h) = handle.take() {
                let _ = h.join();
            }
        }
    }
}
