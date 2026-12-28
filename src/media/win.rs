//! Windows の取得・列挙スレッド内に閉じる初期化と後始末。
use scopeguard::{ScopeGuard, defer, guard};
use windows::{
    Win32::System::Com::*,
    core::{Error, Result as WinResult},
};

pub(super) fn with_mta<T>(name: &str, work: impl FnOnce() -> WinResult<T>) -> Result<T, String> {
    // SAFETY: 専用スレッド上で同期実行し、S_FALSE も含めて成功のたびに一度だけ終了。
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|e| format!("{name} CoInitializeEx: {e}"))?;
    // SAFETY: ガードはこの関数内に留まり、COM を初期化したスレッドで破棄される。
    defer! { unsafe { CoUninitialize() } }
    work().map_err(|e| format!("{name}: {e}"))
}

// 成功した取得にだけ対応させる。通常は終了結果を受け取り、巻き戻し時だけ Drop に任せる。
pub(super) fn with_cleanup<T>(
    name: &str,
    release: impl FnOnce() -> WinResult<()>,
    work: impl FnOnce() -> WinResult<T>,
) -> WinResult<T> {
    let guard = guard(release, |release| {
        let _ = release();
    });
    let result = work();
    finish(name, result, ScopeGuard::into_inner(guard)())
}

pub(super) fn finish<T>(name: &str, result: WinResult<T>, cleanup: WinResult<()>) -> WinResult<T> {
    match (result, cleanup) {
        (result, Ok(())) => result,
        (Ok(_), Err(end)) => Err(Error::new(end.code(), format!("{name}: {}", end.message()))),
        (Err(first), Err(end)) => Err(Error::new(
            first.code(),
            format!("{} / {name}: {end}", first.message()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        panic::{AssertUnwindSafe, catch_unwind},
    };
    use windows::{
        Win32::Foundation::{E_FAIL, E_INVALIDARG},
        core::Error,
    };

    #[test]
    fn releases_nested_resources_once_in_reverse_order_even_on_unwind() {
        for panic in [false, true] {
            let order = Cell::new(0);
            let record = |value| {
                order.set(order.get() * 10 + value);
                Ok(())
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                with_cleanup(
                    "outer",
                    || record(2),
                    || {
                        with_cleanup(
                            "inner",
                            || record(1),
                            || {
                                if panic {
                                    panic!("capture");
                                }
                                Err::<(), _>(Error::from_hresult(E_FAIL))
                            },
                        )
                    },
                )
            }));
            assert_eq!(outcome.is_err(), panic);
            assert_eq!(order.get(), 12);
        }
    }

    #[test]
    fn cleanup_failure_after_success_is_not_retried() {
        let calls = Cell::new(0);
        let result = with_cleanup(
            "Stop",
            || {
                calls.set(calls.get() + 1);
                Err(Error::from_hresult(E_FAIL))
            },
            || Ok(()),
        );
        assert_eq!(result.unwrap_err().code(), E_FAIL);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn reports_capture_and_cleanup_failures_together() {
        with_mta("test", || {
            let err = with_cleanup(
                "Stop",
                || Err(Error::from_hresult(E_FAIL)),
                || Err::<(), _>(Error::from_hresult(E_INVALIDARG)),
            )
            .unwrap_err();
            assert_eq!(err.code(), E_INVALIDARG);
            assert!(err.message().contains("Stop") && err.message().contains("80004005"));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn nested_mta_is_balanced_after_unwind() {
        std::thread::spawn(|| {
            with_mta("outer", || {
                assert!(catch_unwind(|| with_mta::<()>("inner", || panic!("abort"))).is_err());
                // SAFETY: 外側の MTA はまだ有効。出力はローカル変数。
                unsafe {
                    CoGetApartmentType(&mut APTTYPE::default(), &mut APTTYPEQUALIFIER::default())
                }
            })
            .unwrap();
            // SAFETY: MTA の参照が残っていれば STA への変更は失敗する。
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                CoUninitialize();
            }
        })
        .join()
        .unwrap();
    }
}
