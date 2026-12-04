import io

p = r'src\io\mod.rs'
s = io.open(p, encoding='utf-8').read()

if 'fn app_base_dir_skips_shadow_env' in s:
    print('already present')
    raise SystemExit(0)

anchor = '/// 是否星尘**影子目录**（任一路径段名为 `shadow`，忽略大小写）。'
assert anchor in s

tests = '''#[cfg(test)]
mod base_dir_tests {
    use super::*;

    /// 影子目录识别：段名等于 shadow（忽略大小写），不是「包含 shadow 字样」。
    #[test]
    fn is_shadow_dir_matches_segment() {
        assert!(is_shadow_dir(Path::new("/opt/app/shadow/Svc-1a2b")));
        assert!(is_shadow_dir(Path::new("/opt/Shadow")));
        assert!(is_shadow_dir(Path::new("shadow")));
        assert!(!is_shadow_dir(Path::new("/opt/app")));
        assert!(!is_shadow_dir(Path::new("/opt/shadowed/app")));
    }

    /// 环境变量指向影子目录时**必须跳过**，不能把它当部署根。
    #[test]
    fn app_base_dir_skips_shadow_env() {
        let key = "DHRUST_TEST_APP_BASE";
        std::env::set_var(key, "/opt/app/shadow/Svc-1a2b");
        let got = app_base_dir(&[key]);
        std::env::remove_var(key);
        assert!(!is_shadow_dir(&got), "不应把影子目录当部署根：{got:?}");
    }
}

'''

s = s.replace(anchor, tests + anchor, 1)
io.open(p, 'w', encoding='utf-8', newline='').write(s)
print('ok')
