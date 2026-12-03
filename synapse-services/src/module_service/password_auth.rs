//! 密码认证 provider 的调用与审计写入。
//!
//! 自 `module_service.rs` 迁出：BE-05 给审计写入补显式错误日志后，原文件触到
//! 单文件体积棘轮上限（`scripts/ci/check_file_size_ratchet.py`），故按方法边界拆分。

use super::*;

impl ModuleService {
    /// See [`check_password_auth`].
    #[instrument(skip(self))]
    pub async fn check_password_auth(&self, context: &PasswordAuthContext) -> Result<PasswordAuthOutput, ApiError> {
        // 快照 provider 列表后立即释放读锁（BE-05）。
        let providers = self.registry.read().await.password_providers().to_vec();

        if providers.is_empty() {
            return Ok(PasswordAuthOutput { valid: false, user_id: None });
        }

        for provider in providers {
            let start = Instant::now();
            let provider_name = provider.name().to_string();

            match provider.check(context).await {
                Ok(output) => {
                    let execution_time = start.elapsed().as_millis() as i64;

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: provider_name.clone(),
                            module_type: "password_provider".to_string(),
                            event_id: None,
                            room_id: None,
                            execution_time_ms: execution_time,
                            is_success: true,
                            error_message: None,
                            metadata: Some(serde_json::json!({
                                "valid": output.valid,
                                "user_id": output.user_id,
                            })),
                        })
                        .await
                    {
                        warn!(error = %e, provider_name = %provider_name, "模块执行日志写入失败");
                    }

                    if output.valid {
                        return Ok(output);
                    }
                }
                Err(e) => {
                    let execution_time = start.elapsed().as_millis() as i64;
                    let error_msg = e.to_string();

                    error!(
                        module_name = %provider_name,
                        module_type = %"password_provider",
                        username = %context.user_id,
                        execution_time_ms = execution_time,
                        error_message = %error_msg,
                        "Password provider failed"
                    );

                    if let Err(e) = self
                        .storage
                        .create_execution_log(CreateExecutionLogRequest {
                            module_name: provider_name.clone(),
                            module_type: "password_provider".to_string(),
                            event_id: None,
                            room_id: None,
                            execution_time_ms: execution_time,
                            is_success: false,
                            error_message: Some(error_msg),
                            metadata: None,
                        })
                        .await
                    {
                        warn!(error = %e, provider_name = %provider_name, "模块执行日志写入失败");
                    }
                }
            }
        }

        Ok(PasswordAuthOutput { valid: false, user_id: None })
    }
}
