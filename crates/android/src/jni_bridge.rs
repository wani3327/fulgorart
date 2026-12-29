use jni::{
    errors::ThrowRuntimeExAndDefault,
    objects::{JObject, JString},
    EnvUnowned,
};
use std::sync::OnceLock;

#[no_mangle]
pub extern "system" fn Java_art_fulgor_app_Native_init<'a>(
    mut raw: EnvUnowned<'a>,
    _: JObject<'a>,
    context: JObject<'a>,
) {
    raw.with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<ThrowRuntimeExAndDefault>()
}

#[no_mangle]
pub extern "system" fn Java_art_fulgor_app_Native_call<'a>(
    mut raw: EnvUnowned<'a>,
    _: JObject<'a>,
    input: JString<'a>,
    dir: JString<'a>,
) -> JString<'a> {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    raw.with_env(|env| {
        let input = input.try_to_string(env)?;
        let dir = dir.try_to_string(env)?;
        let runtime = RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("Tokio runtime")
        });
        let reply = runtime
            .block_on(super::dispatch(
                &input,
                (!dir.is_empty()).then(|| dir.into()),
            ))
            .unwrap_or_else(|e| serde_json::json!({"error":format!("{e:#}")}));
        env.new_string(reply.to_string())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
