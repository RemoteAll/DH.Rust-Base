//! 锁中毒恢复：`Mutex` / `RwLock` 在「持锁线程 panic」后进入 poisoned 状态，
//! 之后 `lock().unwrap()` 会在**每一次**调用上 panic —— 进程还在，但该能力永久失效。
//!
//! 本模块统一改为 `unwrap_or_else(PoisonError::into_inner)`：取回内部值继续用，只记一条告警。
//! 适用于锁保护的是「计数、时间戳、快照指针、列表」这类**可恢复**状态（绝大多数业务锁）。
//!
//! 用法（替代 `self.inner.lock().unwrap()`）：
//!
//! ```ignore
//! let mut map = dhrust::sync::lock(&self.inner);
//! let cfg = dhrust::sync::read(&self.snapshot);
//! *dhrust::sync::write(&self.snapshot) = fresh;
//! ```
//!
//! 收编自 DH.CentralControl（35 处调用）与 Pek.RAgent 等项目的同款实现。

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// 取互斥锁（中毒时取回内部值并告警）。
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            crate::warn!("锁已中毒（持有者曾 panic），已取回内部值继续运行：{poisoned}");
            poisoned.into_inner()
        }
    }
}

/// 取读锁（中毒时取回内部值并告警）。
pub fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => {
            crate::warn!("读锁已中毒（持有者曾 panic），已取回内部值继续运行：{poisoned}");
            poisoned.into_inner()
        }
    }
}

/// 取写锁（中毒时取回内部值并告警）。
pub fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => {
            crate::warn!("写锁已中毒（持有者曾 panic），已取回内部值继续运行：{poisoned}");
            poisoned.into_inner()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn recovers_from_poisoned_mutex() {
        let m = Arc::new(Mutex::new(7u32));
        let cloned = m.clone();
        // 故意在持锁线程里 panic，让锁中毒
        let _ = std::thread::spawn(move || {
            let _guard = cloned.lock().unwrap();
            panic!("故意 panic 让锁中毒");
        })
        .join();

        assert!(m.lock().is_err(), "确认锁已中毒");
        // 中毒后仍能取到锁并读到原值（而不是继续 panic）
        assert_eq!(*lock(&m), 7);
    }

    #[test]
    fn recovers_from_poisoned_rwlock() {
        let l = Arc::new(RwLock::new(String::from("a")));
        let cloned = l.clone();
        let _ = std::thread::spawn(move || {
            let _guard = cloned.write().unwrap();
            panic!("故意 panic 让写锁中毒");
        })
        .join();

        assert!(l.write().is_err(), "确认写锁已中毒");
        assert_eq!(*read(&l), "a");
        *write(&l) = String::from("b");
        assert_eq!(*read(&l), "b");
    }
}
