; dxc 1.10(5607-b6a4228f)(1.10.2611.19) | -T ps_6_0 -E main -HV 2021 -O3 -Gis
; RenoDXConfig                      cbuffer      NA          NA     CB0   cb13,space50     1
; s_lut                             sampler      NA          NA      S0             s0     1
; t_lut                             texture     f32          3d      T0             t0     1
define void @main() {
  %1 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 0, i1 false)
  %2 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 0, i32 0, i1 false)
  %3 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 0, i32 13, i1 false)
  %4 = call i32 @dx.op.loadInput.i32(i32 4, i32 5, i32 0, i8 0, i32 undef)
  %5 = call float @dx.op.loadInput.f32(i32 4, i32 4, i32 0, i8 0, i32 undef), !dx.precise !29
  %6 = call float @dx.op.loadInput.f32(i32 4, i32 4, i32 0, i8 1, i32 undef), !dx.precise !29
  %7 = call float @dx.op.loadInput.f32(i32 4, i32 3, i32 0, i8 0, i32 undef), !dx.precise !29
  %8 = call float @dx.op.loadInput.f32(i32 4, i32 3, i32 0, i8 1, i32 undef), !dx.precise !29
  %9 = call float @dx.op.loadInput.f32(i32 4, i32 3, i32 0, i8 2, i32 undef), !dx.precise !29
  %10 = call float @dx.op.loadInput.f32(i32 4, i32 2, i32 0, i8 0, i32 undef), !dx.precise !29
  %11 = call float @dx.op.loadInput.f32(i32 4, i32 2, i32 0, i8 1, i32 undef), !dx.precise !29
  %12 = call float @dx.op.loadInput.f32(i32 4, i32 2, i32 0, i8 2, i32 undef), !dx.precise !29
  %13 = call float @dx.op.loadInput.f32(i32 4, i32 1, i32 0, i8 0, i32 undef), !dx.precise !29
  %14 = call float @dx.op.loadInput.f32(i32 4, i32 1, i32 0, i8 1, i32 undef), !dx.precise !29
  %15 = call float @dx.op.loadInput.f32(i32 4, i32 1, i32 0, i8 2, i32 undef), !dx.precise !29
  %16 = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 0, i32 undef), !dx.precise !29
  %17 = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 1, i32 undef), !dx.precise !29
  %18 = icmp ne i32 %4, 0
  %19 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 3)
  %20 = extractvalue %dx.types.CBufRet.f32 %19, 3
  %21 = fcmp ogt float %20, 5.000000e-01
  %22 = and i1 %18, %21
  br i1 %22, label %23, label %3985
; <label>:23
  %24 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 0)
  %25 = extractvalue %dx.types.CBufRet.f32 %24, 0
  %26 = call float @dx.op.unary.f32(i32 26, float %25), !dx.precise !29
  %27 = fptosi float %26 to i32
  %28 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 1)
  %29 = extractvalue %dx.types.CBufRet.f32 %28, 0
  %30 = fadd float %29, -1.000000e+00
  %31 = call float @dx.op.unary.f32(i32 6, float %30), !dx.precise !29
  %32 = fcmp ogt float %31, 0x3F50624DE0000000
  br i1 %32, label %70, label %33
; <label>:33
  %34 = extractvalue %dx.types.CBufRet.f32 %28, 1
  %35 = fadd float %34, -1.000000e+00
  %36 = call float @dx.op.unary.f32(i32 6, float %35), !dx.precise !29
  %37 = fcmp ogt float %36, 0x3F50624DE0000000
  br i1 %37, label %70, label %38
; <label>:38
  %39 = extractvalue %dx.types.CBufRet.f32 %28, 2
  %40 = fadd float %39, -1.000000e+00
  %41 = call float @dx.op.unary.f32(i32 6, float %40), !dx.precise !29
  %42 = fcmp ogt float %41, 0x3F50624DE0000000
  br i1 %42, label %70, label %43
; <label>:43
  %44 = extractvalue %dx.types.CBufRet.f32 %28, 3
  %45 = fadd float %44, -1.000000e+00
  %46 = call float @dx.op.unary.f32(i32 6, float %45), !dx.precise !29
  %47 = fcmp ogt float %46, 0x3F50624DE0000000
  br i1 %47, label %70, label %48
; <label>:48
  %49 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %50 = extractvalue %dx.types.CBufRet.f32 %49, 0
  %51 = fadd float %50, -1.000000e+00
  %52 = call float @dx.op.unary.f32(i32 6, float %51), !dx.precise !29
  %53 = fcmp ogt float %52, 0x3F50624DE0000000
  br i1 %53, label %70, label %54
; <label>:54
  %55 = extractvalue %dx.types.CBufRet.f32 %49, 1
  %56 = fadd float %55, -1.000000e+00
  %57 = call float @dx.op.unary.f32(i32 6, float %56), !dx.precise !29
  %58 = fcmp ogt float %57, 0x3F50624DE0000000
  %59 = extractvalue %dx.types.CBufRet.f32 %49, 2
  %60 = fcmp ogt float %59, 0x3F50624DE0000000
  %61 = or i1 %58, %60
  %62 = extractvalue %dx.types.CBufRet.f32 %49, 3
  %63 = fcmp ogt float %62, 0x3F50624DE0000000
  %64 = or i1 %61, %63
  br i1 %64, label %70, label %65
; <label>:65
  %66 = extractvalue %dx.types.CBufRet.f32 %24, 2
  %67 = fadd float %66, -2.030000e+02
  %68 = call float @dx.op.unary.f32(i32 6, float %67), !dx.precise !29
  %69 = fcmp ogt float %68, 5.000000e-01
  br label %70
; <label>:70
  %71 = phi i1 [ true, %54 ], [ true, %48 ], [ true, %43 ], [ true, %38 ], [ true, %33 ], [ true, %23 ], [ %69, %65 ]
  %72 = icmp ne i32 %27, 0
  %73 = or i1 %72, %71
  br i1 %73, label %74, label %3985
; <label>:74
  %75 = extractvalue %dx.types.CBufRet.f32 %24, 1
  %76 = call float @dx.op.binary.f32(i32 35, float %75, float 1.000000e+02), !dx.precise !29
  %77 = extractvalue %dx.types.CBufRet.f32 %24, 2
  %78 = call float @dx.op.binary.f32(i32 35, float %77, float 5.000000e+01), !dx.precise !29
  %79 = call float @dx.op.binary.f32(i32 36, float %78, float %76), !dx.precise !29
  %80 = fdiv float %76, %79
  %81 = call float @dx.op.binary.f32(i32 35, float %80, float 1.000000e+00), !dx.precise !29
  %82 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %13)
  br i1 %82, label %83, label %86
; <label>:83
  %84 = call float @dx.op.binary.f32(i32 35, float %13, float 0.000000e+00), !dx.precise !29
  %85 = call float @dx.op.binary.f32(i32 36, float %84, float 6.550400e+04), !dx.precise !29
  br label %86
; <label>:86
  %87 = phi float [ %85, %83 ], [ 0.000000e+00, %74 ]
  %88 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %14)
  br i1 %88, label %89, label %92
; <label>:89
  %90 = call float @dx.op.binary.f32(i32 35, float %14, float 0.000000e+00), !dx.precise !29
  %91 = call float @dx.op.binary.f32(i32 36, float %90, float 6.550400e+04), !dx.precise !29
  br label %92
; <label>:92
  %93 = phi float [ %91, %89 ], [ 0.000000e+00, %86 ]
  %94 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %15)
  br i1 %94, label %95, label %98
; <label>:95
  %96 = call float @dx.op.binary.f32(i32 35, float %15, float 0.000000e+00), !dx.precise !29
  %97 = call float @dx.op.binary.f32(i32 36, float %96, float 6.550400e+04), !dx.precise !29
  br label %98
; <label>:98
  %99 = phi float [ %97, %95 ], [ 0.000000e+00, %92 ]
  %100 = fdiv float %87, 2.030000e+02
  %101 = fdiv float %93, 2.030000e+02
  %102 = fdiv float %99, 2.030000e+02
  %103 = icmp eq i32 %27, 0
  br i1 %103, label %104, label %334
; <label>:104
  %105 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %100)
  br i1 %105, label %106, label %109
; <label>:106
  %107 = call float @dx.op.binary.f32(i32 35, float %100, float 0.000000e+00), !dx.precise !29
  %108 = call float @dx.op.binary.f32(i32 36, float %107, float 6.550400e+04), !dx.precise !29
  br label %109
; <label>:109
  %110 = phi float [ %108, %106 ], [ 0.000000e+00, %104 ]
  %111 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %101)
  br i1 %111, label %112, label %115
; <label>:112
  %113 = call float @dx.op.binary.f32(i32 35, float %101, float 0.000000e+00), !dx.precise !29
  %114 = call float @dx.op.binary.f32(i32 36, float %113, float 6.550400e+04), !dx.precise !29
  br label %115
; <label>:115
  %116 = phi float [ %114, %112 ], [ 0.000000e+00, %109 ]
  %117 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %102)
  br i1 %117, label %118, label %121
; <label>:118
  %119 = call float @dx.op.binary.f32(i32 35, float %102, float 0.000000e+00), !dx.precise !29
  %120 = call float @dx.op.binary.f32(i32 36, float %119, float 6.550400e+04), !dx.precise !29
  br label %121
; <label>:121
  %122 = phi float [ %120, %118 ], [ 0.000000e+00, %115 ]
  %123 = call float @dx.op.binary.f32(i32 35, float %29, float 0.000000e+00), !dx.precise !29
  %124 = fmul float %110, %123
  %125 = fmul float %116, %123
  %126 = fmul float %122, %123
  %127 = call float @dx.op.dot3.f32(i32 55, float %124, float %125, float %126, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %128 = fcmp ogt float %127, 0x3EB0C6F7A0000000
  br i1 %128, label %129, label %192
; <label>:129
  %130 = extractvalue %dx.types.CBufRet.f32 %28, 3
  %131 = fadd float %130, -1.000000e+00
  %132 = call float @dx.op.unary.f32(i32 6, float %131), !dx.precise !29
  %133 = fcmp ogt float %132, 0x3F50624DE0000000
  br i1 %133, label %134, label %142
; <label>:134
  %135 = call float @dx.op.binary.f32(i32 35, float %130, float 0x3FA99999A0000000), !dx.precise !29
  %136 = fdiv float %127, 0x3FC70A3D80000000
  %137 = call float @dx.op.binary.f32(i32 35, float %136, float 0x3EB0C6F7A0000000), !dx.precise !29
  %138 = call float @dx.op.unary.f32(i32 23, float %137), !dx.precise !29
  %139 = fmul float %135, %138
  %140 = call float @dx.op.unary.f32(i32 21, float %139), !dx.precise !29
  %141 = fmul float %140, 0x3FC70A3D80000000
  br label %142
; <label>:142
  %143 = phi float [ %141, %134 ], [ %127, %129 ]
  %144 = extractvalue %dx.types.CBufRet.f32 %28, 1
  %145 = fadd float %144, -1.000000e+00
  %146 = call float @dx.op.unary.f32(i32 6, float %145), !dx.precise !29
  %147 = fcmp ogt float %146, 0x3F50624DE0000000
  %148 = fcmp ogt float %143, 0x3FC70A3D80000000
  %149 = and i1 %148, %147
  br i1 %149, label %150, label %157
; <label>:150
  %151 = call float @dx.op.binary.f32(i32 35, float %144, float 0x3FA99999A0000000), !dx.precise !29
  %152 = fdiv float %143, 0x3FC70A3D80000000
  %153 = call float @dx.op.unary.f32(i32 23, float %152), !dx.precise !29
  %154 = fmul float %151, %153
  %155 = call float @dx.op.unary.f32(i32 21, float %154), !dx.precise !29
  %156 = fmul float %155, 0x3FC70A3D80000000
  br label %157
; <label>:157
  %158 = phi float [ %156, %150 ], [ %143, %142 ]
  %159 = extractvalue %dx.types.CBufRet.f32 %28, 2
  %160 = fadd float %159, -1.000000e+00
  %161 = call float @dx.op.unary.f32(i32 6, float %160), !dx.precise !29
  %162 = fcmp ogt float %161, 0x3F50624DE0000000
  %163 = fcmp olt float %158, 0x3FC70A3D80000000
  %164 = and i1 %163, %162
  br i1 %164, label %165, label %176
; <label>:165
  %166 = fdiv float %158, 0x3FC70A3D80000000
  %167 = call float @dx.op.unary.f32(i32 7, float %166), !dx.precise !29
  %168 = call float @dx.op.binary.f32(i32 35, float %159, float 0.000000e+00), !dx.precise !29
  %169 = call float @dx.op.binary.f32(i32 36, float %168, float 2.000000e+00), !dx.precise !29
  %170 = fsub float 1.000000e+00, %169
  %171 = call float @dx.op.unary.f32(i32 21, float %170), !dx.precise !29
  %172 = call float @dx.op.unary.f32(i32 23, float %167), !dx.precise !29
  %173 = fmul float %171, %172
  %174 = call float @dx.op.unary.f32(i32 21, float %173), !dx.precise !29
  %175 = fmul float %174, 0x3FC70A3D80000000
  br label %176
; <label>:176
  %177 = phi float [ %175, %165 ], [ %158, %157 ]
  %178 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %179 = extractvalue %dx.types.CBufRet.f32 %178, 3
  %180 = fcmp ogt float %179, 0x3F50624DE0000000
  br i1 %180, label %181, label %186
; <label>:181
  %182 = fmul float %179, 0x3F747AE140000000
  %183 = fadd float %177, %182
  %184 = fdiv float %177, %183
  %185 = fmul float %177, %184
  br label %186
; <label>:186
  %187 = phi float [ %185, %181 ], [ %177, %176 ]
  %188 = fdiv float %187, %127
  %189 = fmul float %124, %188
  %190 = fmul float %125, %188
  %191 = fmul float %126, %188
  br label %192
; <label>:192
  %193 = phi float [ %189, %186 ], [ %124, %121 ]
  %194 = phi float [ %190, %186 ], [ %125, %121 ]
  %195 = phi float [ %191, %186 ], [ %126, %121 ]
  %196 = call float @dx.op.dot3.f32(i32 55, float %193, float %194, float %195, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %197 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %198 = extractvalue %dx.types.CBufRet.f32 %197, 0
  %199 = fadd float %198, -1.000000e+00
  %200 = call float @dx.op.unary.f32(i32 6, float %199), !dx.precise !29
  %201 = fcmp ogt float %200, 0x3F50624DE0000000
  br i1 %201, label %202, label %229
; <label>:202
  %203 = fcmp ugt float %198, 1.000000e+00
  %204 = fsub float %193, %196
  %205 = fsub float %194, %196
  %206 = fsub float %195, %196
  br i1 %203, label %209, label %207
; <label>:207
  %208 = call float @dx.op.binary.f32(i32 35, float %198, float 0.000000e+00), !dx.precise !29
  br label %218
; <label>:209
  %210 = call float @dx.op.binary.f32(i32 36, float %194, float %195), !dx.precise !29
  %211 = call float @dx.op.binary.f32(i32 36, float %193, float %210), !dx.precise !29
  %212 = fadd float %211, 0x3EB0C6F7A0000000
  %213 = fcmp ogt float %196, %212
  %214 = fsub float %196, %211
  %215 = fdiv float %196, %214
  %216 = select i1 %213, float %215, float %198
  %217 = call float @dx.op.binary.f32(i32 36, float %198, float %216), !dx.precise !29
  br label %218
; <label>:218
  %219 = phi float [ %208, %207 ], [ %217, %209 ]
  %220 = fmul float %206, %219
  %221 = fmul float %205, %219
  %222 = fmul float %204, %219
  %223 = fadd float %196, %222
  %224 = fadd float %196, %221
  %225 = fadd float %196, %220
  %226 = call float @dx.op.binary.f32(i32 35, float %223, float 0.000000e+00), !dx.precise !29
  %227 = call float @dx.op.binary.f32(i32 35, float %224, float 0.000000e+00), !dx.precise !29
  %228 = call float @dx.op.binary.f32(i32 35, float %225, float 0.000000e+00), !dx.precise !29
  br label %229
; <label>:229
  %230 = phi float [ %226, %218 ], [ %193, %192 ]
  %231 = phi float [ %227, %218 ], [ %194, %192 ]
  %232 = phi float [ %228, %218 ], [ %195, %192 ]
  %233 = extractvalue %dx.types.CBufRet.f32 %197, 1
  %234 = fadd float %233, -1.000000e+00
  %235 = call float @dx.op.unary.f32(i32 6, float %234), !dx.precise !29
  %236 = fcmp ogt float %235, 0x3F50624DE0000000
  %237 = fcmp ogt float %196, 0x3FC70A3D80000000
  %238 = and i1 %237, %236
  br i1 %238, label %239, label %277
; <label>:239
  %240 = call float @dx.op.binary.f32(i32 35, float %81, float 1.000000e+00), !dx.precise !29
  %241 = fadd float %240, 0xBFC70A3D80000000
  %242 = fadd float %196, 0xBFC70A3D80000000
  %243 = fdiv float %242, %241
  %244 = call float @dx.op.unary.f32(i32 7, float %243), !dx.precise !29
  %245 = fmul float %244, 2.000000e+00
  %246 = fsub float 3.000000e+00, %245
  %247 = fmul float %244, %246
  %248 = fmul float %244, %247
  %249 = fmul float %234, %248
  %250 = fadd float %249, 1.000000e+00
  %251 = fcmp ugt float %250, 1.000000e+00
  %252 = fsub float %230, %196
  %253 = fsub float %231, %196
  %254 = fsub float %232, %196
  br i1 %251, label %257, label %255
; <label>:255
  %256 = call float @dx.op.binary.f32(i32 35, float %250, float 0.000000e+00), !dx.precise !29
  br label %266
; <label>:257
  %258 = call float @dx.op.binary.f32(i32 36, float %231, float %232), !dx.precise !29
  %259 = call float @dx.op.binary.f32(i32 36, float %230, float %258), !dx.precise !29
  %260 = fadd float %259, 0x3EB0C6F7A0000000
  %261 = fcmp ogt float %196, %260
  %262 = fsub float %196, %259
  %263 = fdiv float %196, %262
  %264 = select i1 %261, float %263, float %250
  %265 = call float @dx.op.binary.f32(i32 36, float %250, float %264), !dx.precise !29
  br label %266
; <label>:266
  %267 = phi float [ %256, %255 ], [ %265, %257 ]
  %268 = fmul float %254, %267
  %269 = fmul float %253, %267
  %270 = fmul float %252, %267
  %271 = fadd float %196, %270
  %272 = fadd float %196, %269
  %273 = fadd float %196, %268
  %274 = call float @dx.op.binary.f32(i32 35, float %271, float 0.000000e+00), !dx.precise !29
  %275 = call float @dx.op.binary.f32(i32 35, float %272, float 0.000000e+00), !dx.precise !29
  %276 = call float @dx.op.binary.f32(i32 35, float %273, float 0.000000e+00), !dx.precise !29
  br label %277
; <label>:277
  %278 = phi float [ %274, %266 ], [ %230, %229 ]
  %279 = phi float [ %275, %266 ], [ %231, %229 ]
  %280 = phi float [ %276, %266 ], [ %232, %229 ]
  %281 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %278)
  br i1 %281, label %282, label %285
; <label>:282
  %283 = call float @dx.op.binary.f32(i32 35, float %278, float 0.000000e+00), !dx.precise !29
  %284 = call float @dx.op.binary.f32(i32 36, float %283, float 6.550400e+04), !dx.precise !29
  br label %285
; <label>:285
  %286 = phi float [ %284, %282 ], [ 0.000000e+00, %277 ]
  %287 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %279)
  br i1 %287, label %288, label %291
; <label>:288
  %289 = call float @dx.op.binary.f32(i32 35, float %279, float 0.000000e+00), !dx.precise !29
  %290 = call float @dx.op.binary.f32(i32 36, float %289, float 6.550400e+04), !dx.precise !29
  br label %291
; <label>:291
  %292 = phi float [ %290, %288 ], [ 0.000000e+00, %285 ]
  %293 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %280)
  br i1 %293, label %294, label %297
; <label>:294
  %295 = call float @dx.op.binary.f32(i32 35, float %280, float 0.000000e+00), !dx.precise !29
  %296 = call float @dx.op.binary.f32(i32 36, float %295, float 6.550400e+04), !dx.precise !29
  br label %297
; <label>:297
  %298 = phi float [ %296, %294 ], [ 0.000000e+00, %291 ]
  %299 = extractvalue %dx.types.CBufRet.f32 %197, 2
  %300 = fcmp ogt float %299, 0x3F50624DE0000000
  br i1 %300, label %301, label %321
; <label>:301
  %302 = call float @dx.op.dot3.f32(i32 55, float %286, float %292, float %298, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %303 = call float @dx.op.binary.f32(i32 35, float %302, float 0.000000e+00), !dx.precise !29
  %304 = fadd float %303, 0xBFC70A3D80000000
  %305 = fadd float %81, 0xBFC70A3D80000000
  %306 = call float @dx.op.binary.f32(i32 35, float %305, float 0x3FB99999A0000000), !dx.precise !29
  %307 = fdiv float %304, %306
  %308 = call float @dx.op.unary.f32(i32 7, float %307), !dx.precise !29
  %309 = fmul float %299, %308
  %310 = fmul float %308, %309
  %311 = call float @dx.op.unary.f32(i32 7, float %310), !dx.precise !29
  %312 = fsub float %303, %286
  %313 = fsub float %303, %292
  %314 = fsub float %303, %298
  %315 = fmul float %312, %311
  %316 = fmul float %313, %311
  %317 = fmul float %314, %311
  %318 = fadd float %286, %315
  %319 = fadd float %292, %316
  %320 = fadd float %298, %317
  br label %321
; <label>:321
  %322 = phi float [ %318, %301 ], [ %286, %297 ]
  %323 = phi float [ %319, %301 ], [ %292, %297 ]
  %324 = phi float [ %320, %301 ], [ %298, %297 ]
  %325 = call float @dx.op.binary.f32(i32 35, float %322, float 0.000000e+00), !dx.precise !29
  %326 = call float @dx.op.binary.f32(i32 35, float %323, float 0.000000e+00), !dx.precise !29
  %327 = call float @dx.op.binary.f32(i32 35, float %324, float 0.000000e+00), !dx.precise !29
  %328 = call float @dx.op.binary.f32(i32 36, float %325, float %81), !dx.precise !29
  %329 = call float @dx.op.binary.f32(i32 36, float %326, float %81), !dx.precise !29
  %330 = call float @dx.op.binary.f32(i32 36, float %327, float %81), !dx.precise !29
  %331 = fmul float %79, %328
  %332 = fmul float %79, %329
  %333 = fmul float %79, %330
  br label %3985
; <label>:334
  %335 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %10)
  br i1 %335, label %336, label %339
; <label>:336
  %337 = call float @dx.op.binary.f32(i32 35, float %10, float 0.000000e+00), !dx.precise !29
  %338 = call float @dx.op.binary.f32(i32 36, float %337, float 6.550400e+04), !dx.precise !29
  br label %339
; <label>:339
  %340 = phi float [ %338, %336 ], [ 0.000000e+00, %334 ]
  %341 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %11)
  br i1 %341, label %342, label %345
; <label>:342
  %343 = call float @dx.op.binary.f32(i32 35, float %11, float 0.000000e+00), !dx.precise !29
  %344 = call float @dx.op.binary.f32(i32 36, float %343, float 6.550400e+04), !dx.precise !29
  br label %345
; <label>:345
  %346 = phi float [ %344, %342 ], [ 0.000000e+00, %339 ]
  %347 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %12)
  br i1 %347, label %348, label %351
; <label>:348
  %349 = call float @dx.op.binary.f32(i32 35, float %12, float 0.000000e+00), !dx.precise !29
  %350 = call float @dx.op.binary.f32(i32 36, float %349, float 6.550400e+04), !dx.precise !29
  br label %351
; <label>:351
  %352 = phi float [ %350, %348 ], [ 0.000000e+00, %345 ]
  %353 = call float @dx.op.unary.f32(i32 21, float %7), !dx.precise !29
  %354 = fmul float %353, 0x3FC70A3D80000000
  %355 = call float @dx.op.unary.f32(i32 21, float %8), !dx.precise !29
  %356 = fmul float %355, 0x3FC70A3D80000000
  %357 = call float @dx.op.unary.f32(i32 21, float %9), !dx.precise !29
  %358 = fmul float %357, 0x3FC70A3D80000000
  %359 = fadd float %354, 0xBF696FC420000000
  %360 = fadd float %356, 0xBF696FC420000000
  %361 = fadd float %358, 0xBF696FC420000000
  %362 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %359)
  br i1 %362, label %363, label %366
; <label>:363
  %364 = call float @dx.op.binary.f32(i32 35, float %359, float 0.000000e+00), !dx.precise !29
  %365 = call float @dx.op.binary.f32(i32 36, float %364, float 6.550400e+04), !dx.precise !29
  br label %366
; <label>:366
  %367 = phi float [ %365, %363 ], [ 0.000000e+00, %351 ]
  %368 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %360)
  br i1 %368, label %369, label %372
; <label>:369
  %370 = call float @dx.op.binary.f32(i32 35, float %360, float 0.000000e+00), !dx.precise !29
  %371 = call float @dx.op.binary.f32(i32 36, float %370, float 6.550400e+04), !dx.precise !29
  br label %372
; <label>:372
  %373 = phi float [ %371, %369 ], [ 0.000000e+00, %366 ]
  %374 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %361)
  br i1 %374, label %375, label %378
; <label>:375
  %376 = call float @dx.op.binary.f32(i32 35, float %361, float 0.000000e+00), !dx.precise !29
  %377 = call float @dx.op.binary.f32(i32 36, float %376, float 6.550400e+04), !dx.precise !29
  br label %378
; <label>:378
  %379 = phi float [ %377, %375 ], [ 0.000000e+00, %372 ]
  %380 = call float @dx.op.dot3.f32(i32 55, float %340, float %346, float %352, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %381 = call float @dx.op.dot3.f32(i32 55, float %367, float %373, float %379, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %382 = call float @dx.op.dot3.f32(i32 55, float %100, float %101, float %102, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %383 = fcmp ogt float %380, 1.600000e+01
  %384 = fcmp ogt float %380, %381
  %385 = and i1 %383, %384
  br i1 %385, label %386, label %397
; <label>:386
  %387 = fadd float %380, -1.600000e+01
  %388 = fmul float %387, 3.125000e-02
  %389 = call float @dx.op.unary.f32(i32 7, float %388), !dx.precise !29
  %390 = fmul float %389, 2.000000e+00
  %391 = fsub float 3.000000e+00, %390
  %392 = fmul float %389, %391
  %393 = fmul float %389, %392
  %394 = fsub float %380, %381
  %395 = fmul float %394, %393
  %396 = fadd float %381, %395
  br label %397
; <label>:397
  %398 = phi float [ %396, %386 ], [ %381, %378 ]
  %399 = call float @dx.op.tertiary.f32(i32 46, float %5, float 0x3FE30AF340000000, float %6), !dx.precise !29
  %400 = call %dx.types.ResRet.f32 @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %1, %dx.types.Handle %2, float %399, float %399, float %399, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)
  %401 = extractvalue %dx.types.ResRet.f32 %400, 0
  %402 = extractvalue %dx.types.ResRet.f32 %400, 1
  %403 = extractvalue %dx.types.ResRet.f32 %400, 2
  %404 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %401)
  br i1 %404, label %405, label %408
; <label>:405
  %406 = call float @dx.op.binary.f32(i32 35, float %401, float 0.000000e+00), !dx.precise !29
  %407 = call float @dx.op.binary.f32(i32 36, float %406, float 6.550400e+04), !dx.precise !29
  br label %408
; <label>:408
  %409 = phi float [ %407, %405 ], [ 0.000000e+00, %397 ]
  %410 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %402)
  br i1 %410, label %411, label %414
; <label>:411
  %412 = call float @dx.op.binary.f32(i32 35, float %402, float 0.000000e+00), !dx.precise !29
  %413 = call float @dx.op.binary.f32(i32 36, float %412, float 6.550400e+04), !dx.precise !29
  br label %414
; <label>:414
  %415 = phi float [ %413, %411 ], [ 0.000000e+00, %408 ]
  %416 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %403)
  br i1 %416, label %417, label %420
; <label>:417
  %418 = call float @dx.op.binary.f32(i32 35, float %403, float 0.000000e+00), !dx.precise !29
  %419 = call float @dx.op.binary.f32(i32 36, float %418, float 6.550400e+04), !dx.precise !29
  br label %420
; <label>:420
  %421 = phi float [ %419, %417 ], [ 0.000000e+00, %414 ]
  %422 = call float @dx.op.dot3.f32(i32 55, float %409, float %415, float %421, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %423 = fdiv float %422, 2.030000e+02
  %424 = call %dx.types.ResRet.f32 @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %1, %dx.types.Handle %2, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)
  %425 = extractvalue %dx.types.ResRet.f32 %424, 0
  %426 = extractvalue %dx.types.ResRet.f32 %424, 1
  %427 = extractvalue %dx.types.ResRet.f32 %424, 2
  %428 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %425)
  br i1 %428, label %429, label %432
; <label>:429
  %430 = call float @dx.op.binary.f32(i32 35, float %425, float 0.000000e+00), !dx.precise !29
  %431 = call float @dx.op.binary.f32(i32 36, float %430, float 6.550400e+04), !dx.precise !29
  br label %432
; <label>:432
  %433 = phi float [ %431, %429 ], [ 0.000000e+00, %420 ]
  %434 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %426)
  br i1 %434, label %435, label %438
; <label>:435
  %436 = call float @dx.op.binary.f32(i32 35, float %426, float 0.000000e+00), !dx.precise !29
  %437 = call float @dx.op.binary.f32(i32 36, float %436, float 6.550400e+04), !dx.precise !29
  br label %438
; <label>:438
  %439 = phi float [ %437, %435 ], [ 0.000000e+00, %432 ]
  %440 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %427)
  br i1 %440, label %441, label %444
; <label>:441
  %442 = call float @dx.op.binary.f32(i32 35, float %427, float 0.000000e+00), !dx.precise !29
  %443 = call float @dx.op.binary.f32(i32 36, float %442, float 6.550400e+04), !dx.precise !29
  br label %444
; <label>:444
  %445 = phi float [ %443, %441 ], [ 0.000000e+00, %438 ]
  %446 = call float @dx.op.dot3.f32(i32 55, float %433, float %439, float %445, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %447 = fdiv float %446, 2.030000e+02
  %448 = call float @dx.op.binary.f32(i32 35, float %423, float 0x3FB99999A0000000), !dx.precise !29
  %449 = call float @dx.op.binary.f32(i32 36, float %448, float 1.500000e+00), !dx.precise !29
  %450 = fmul float %398, %449
  %451 = fmul float %447, 0x3FE4CCCCC0000000
  %452 = call float @dx.op.binary.f32(i32 35, float %451, float 1.500000e+00), !dx.precise !29
  %453 = fcmp ogt float %447, 1.500000e+00
  %454 = fcmp ogt float %382, %452
  %455 = and i1 %453, %454
  %456 = fcmp ogt float %450, %382
  %457 = and i1 %456, %455
  br i1 %457, label %458, label %484
; <label>:458
  %459 = call float @dx.op.binary.f32(i32 35, float %447, float 1.000000e+00), !dx.precise !29
  %460 = fdiv float %81, %459
  %461 = fmul float %460, 1.500000e+00
  %462 = call float @dx.op.binary.f32(i32 35, float %461, float 4.000000e+00), !dx.precise !29
  %463 = call float @dx.op.binary.f32(i32 35, float %462, float 4.000000e+00), !dx.precise !29
  %464 = call float @dx.op.binary.f32(i32 36, float %463, float 1.600000e+01), !dx.precise !29
  %465 = fmul float %447, 0x3FEE666660000000
  %466 = fadd float %452, 0x3FC3333340000000
  %467 = call float @dx.op.binary.f32(i32 35, float %465, float %466), !dx.precise !29
  %468 = fsub float %467, %452
  %469 = fsub float %382, %452
  %470 = fdiv float %469, %468
  %471 = call float @dx.op.unary.f32(i32 7, float %470), !dx.precise !29
  %472 = fmul float %471, 2.000000e+00
  %473 = fsub float 3.000000e+00, %472
  %474 = fmul float %471, %473
  %475 = fmul float %471, %474
  %476 = fsub float %450, %382
  %477 = fmul float %476, %475
  %478 = fadd float %382, %477
  %479 = fdiv float %478, %382
  %480 = call float @dx.op.binary.f32(i32 36, float %479, float %464), !dx.precise !29
  %481 = fmul float %100, %480
  %482 = fmul float %101, %480
  %483 = fmul float %102, %480
  br label %484
; <label>:484
  %485 = phi float [ %481, %458 ], [ %100, %444 ]
  %486 = phi float [ %482, %458 ], [ %101, %444 ]
  %487 = phi float [ %483, %458 ], [ %102, %444 ]
  %488 = extractvalue %dx.types.CBufRet.f32 %19, 1
  %489 = call float @dx.op.unary.f32(i32 7, float %488), !dx.precise !29
  %490 = fsub float %485, %340
  %491 = fsub float %486, %346
  %492 = fsub float %487, %352
  %493 = fmul float %490, %489
  %494 = fmul float %491, %489
  %495 = fmul float %492, %489
  %496 = fadd float %340, %493
  %497 = fadd float %346, %494
  %498 = fadd float %352, %495
  %499 = add i32 %27, -5
  %500 = icmp ugt i32 %499, 1
  br i1 %500, label %501, label %694
; <label>:501
  %502 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %496)
  br i1 %502, label %503, label %506
; <label>:503
  %504 = call float @dx.op.binary.f32(i32 35, float %496, float 0.000000e+00), !dx.precise !29
  %505 = call float @dx.op.binary.f32(i32 36, float %504, float 6.550400e+04), !dx.precise !29
  br label %506
; <label>:506
  %507 = phi float [ %505, %503 ], [ 0.000000e+00, %501 ]
  %508 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %497)
  br i1 %508, label %509, label %512
; <label>:509
  %510 = call float @dx.op.binary.f32(i32 35, float %497, float 0.000000e+00), !dx.precise !29
  %511 = call float @dx.op.binary.f32(i32 36, float %510, float 6.550400e+04), !dx.precise !29
  br label %512
; <label>:512
  %513 = phi float [ %511, %509 ], [ 0.000000e+00, %506 ]
  %514 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %498)
  br i1 %514, label %515, label %518
; <label>:515
  %516 = call float @dx.op.binary.f32(i32 35, float %498, float 0.000000e+00), !dx.precise !29
  %517 = call float @dx.op.binary.f32(i32 36, float %516, float 6.550400e+04), !dx.precise !29
  br label %518
; <label>:518
  %519 = phi float [ %517, %515 ], [ 0.000000e+00, %512 ]
  %520 = call float @dx.op.binary.f32(i32 35, float %29, float 0.000000e+00), !dx.precise !29
  %521 = fmul float %507, %520
  %522 = fmul float %513, %520
  %523 = fmul float %519, %520
  %524 = call float @dx.op.dot3.f32(i32 55, float %521, float %522, float %523, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %525 = fcmp ogt float %524, 0x3EB0C6F7A0000000
  br i1 %525, label %526, label %589
; <label>:526
  %527 = extractvalue %dx.types.CBufRet.f32 %28, 3
  %528 = fadd float %527, -1.000000e+00
  %529 = call float @dx.op.unary.f32(i32 6, float %528), !dx.precise !29
  %530 = fcmp ogt float %529, 0x3F50624DE0000000
  br i1 %530, label %531, label %539
; <label>:531
  %532 = call float @dx.op.binary.f32(i32 35, float %527, float 0x3FA99999A0000000), !dx.precise !29
  %533 = fdiv float %524, 0x3FC70A3D80000000
  %534 = call float @dx.op.binary.f32(i32 35, float %533, float 0x3EB0C6F7A0000000), !dx.precise !29
  %535 = call float @dx.op.unary.f32(i32 23, float %534), !dx.precise !29
  %536 = fmul float %532, %535
  %537 = call float @dx.op.unary.f32(i32 21, float %536), !dx.precise !29
  %538 = fmul float %537, 0x3FC70A3D80000000
  br label %539
; <label>:539
  %540 = phi float [ %538, %531 ], [ %524, %526 ]
  %541 = extractvalue %dx.types.CBufRet.f32 %28, 1
  %542 = fadd float %541, -1.000000e+00
  %543 = call float @dx.op.unary.f32(i32 6, float %542), !dx.precise !29
  %544 = fcmp ogt float %543, 0x3F50624DE0000000
  %545 = fcmp ogt float %540, 0x3FC70A3D80000000
  %546 = and i1 %545, %544
  br i1 %546, label %547, label %554
; <label>:547
  %548 = call float @dx.op.binary.f32(i32 35, float %541, float 0x3FA99999A0000000), !dx.precise !29
  %549 = fdiv float %540, 0x3FC70A3D80000000
  %550 = call float @dx.op.unary.f32(i32 23, float %549), !dx.precise !29
  %551 = fmul float %548, %550
  %552 = call float @dx.op.unary.f32(i32 21, float %551), !dx.precise !29
  %553 = fmul float %552, 0x3FC70A3D80000000
  br label %554
; <label>:554
  %555 = phi float [ %553, %547 ], [ %540, %539 ]
  %556 = extractvalue %dx.types.CBufRet.f32 %28, 2
  %557 = fadd float %556, -1.000000e+00
  %558 = call float @dx.op.unary.f32(i32 6, float %557), !dx.precise !29
  %559 = fcmp ogt float %558, 0x3F50624DE0000000
  %560 = fcmp olt float %555, 0x3FC70A3D80000000
  %561 = and i1 %560, %559
  br i1 %561, label %562, label %573
; <label>:562
  %563 = fdiv float %555, 0x3FC70A3D80000000
  %564 = call float @dx.op.unary.f32(i32 7, float %563), !dx.precise !29
  %565 = call float @dx.op.binary.f32(i32 35, float %556, float 0.000000e+00), !dx.precise !29
  %566 = call float @dx.op.binary.f32(i32 36, float %565, float 2.000000e+00), !dx.precise !29
  %567 = fsub float 1.000000e+00, %566
  %568 = call float @dx.op.unary.f32(i32 21, float %567), !dx.precise !29
  %569 = call float @dx.op.unary.f32(i32 23, float %564), !dx.precise !29
  %570 = fmul float %568, %569
  %571 = call float @dx.op.unary.f32(i32 21, float %570), !dx.precise !29
  %572 = fmul float %571, 0x3FC70A3D80000000
  br label %573
; <label>:573
  %574 = phi float [ %572, %562 ], [ %555, %554 ]
  %575 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %576 = extractvalue %dx.types.CBufRet.f32 %575, 3
  %577 = fcmp ogt float %576, 0x3F50624DE0000000
  br i1 %577, label %578, label %583
; <label>:578
  %579 = fmul float %576, 0x3F747AE140000000
  %580 = fadd float %574, %579
  %581 = fdiv float %574, %580
  %582 = fmul float %574, %581
  br label %583
; <label>:583
  %584 = phi float [ %582, %578 ], [ %574, %573 ]
  %585 = fdiv float %584, %524
  %586 = fmul float %521, %585
  %587 = fmul float %522, %585
  %588 = fmul float %523, %585
  br label %589
; <label>:589
  %590 = phi float [ %586, %583 ], [ %521, %518 ]
  %591 = phi float [ %587, %583 ], [ %522, %518 ]
  %592 = phi float [ %588, %583 ], [ %523, %518 ]
  %593 = call float @dx.op.dot3.f32(i32 55, float %590, float %591, float %592, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %594 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %595 = extractvalue %dx.types.CBufRet.f32 %594, 0
  %596 = fadd float %595, -1.000000e+00
  %597 = call float @dx.op.unary.f32(i32 6, float %596), !dx.precise !29
  %598 = fcmp ogt float %597, 0x3F50624DE0000000
  br i1 %598, label %599, label %626
; <label>:599
  %600 = fcmp ugt float %595, 1.000000e+00
  %601 = fsub float %590, %593
  %602 = fsub float %591, %593
  %603 = fsub float %592, %593
  br i1 %600, label %606, label %604
; <label>:604
  %605 = call float @dx.op.binary.f32(i32 35, float %595, float 0.000000e+00), !dx.precise !29
  br label %615
; <label>:606
  %607 = call float @dx.op.binary.f32(i32 36, float %591, float %592), !dx.precise !29
  %608 = call float @dx.op.binary.f32(i32 36, float %590, float %607), !dx.precise !29
  %609 = fadd float %608, 0x3EB0C6F7A0000000
  %610 = fcmp ogt float %593, %609
  %611 = fsub float %593, %608
  %612 = fdiv float %593, %611
  %613 = select i1 %610, float %612, float %595
  %614 = call float @dx.op.binary.f32(i32 36, float %595, float %613), !dx.precise !29
  br label %615
; <label>:615
  %616 = phi float [ %605, %604 ], [ %614, %606 ]
  %617 = fmul float %603, %616
  %618 = fmul float %602, %616
  %619 = fmul float %601, %616
  %620 = fadd float %593, %619
  %621 = fadd float %593, %618
  %622 = fadd float %593, %617
  %623 = call float @dx.op.binary.f32(i32 35, float %620, float 0.000000e+00), !dx.precise !29
  %624 = call float @dx.op.binary.f32(i32 35, float %621, float 0.000000e+00), !dx.precise !29
  %625 = call float @dx.op.binary.f32(i32 35, float %622, float 0.000000e+00), !dx.precise !29
  br label %626
; <label>:626
  %627 = phi float [ %623, %615 ], [ %590, %589 ]
  %628 = phi float [ %624, %615 ], [ %591, %589 ]
  %629 = phi float [ %625, %615 ], [ %592, %589 ]
  %630 = extractvalue %dx.types.CBufRet.f32 %594, 1
  %631 = fadd float %630, -1.000000e+00
  %632 = call float @dx.op.unary.f32(i32 6, float %631), !dx.precise !29
  %633 = fcmp ogt float %632, 0x3F50624DE0000000
  %634 = fcmp ogt float %593, 0x3FC70A3D80000000
  %635 = and i1 %634, %633
  br i1 %635, label %636, label %674
; <label>:636
  %637 = call float @dx.op.binary.f32(i32 35, float %81, float 1.000000e+00), !dx.precise !29
  %638 = fadd float %637, 0xBFC70A3D80000000
  %639 = fadd float %593, 0xBFC70A3D80000000
  %640 = fdiv float %639, %638
  %641 = call float @dx.op.unary.f32(i32 7, float %640), !dx.precise !29
  %642 = fmul float %641, 2.000000e+00
  %643 = fsub float 3.000000e+00, %642
  %644 = fmul float %641, %643
  %645 = fmul float %641, %644
  %646 = fmul float %631, %645
  %647 = fadd float %646, 1.000000e+00
  %648 = fcmp ugt float %647, 1.000000e+00
  %649 = fsub float %627, %593
  %650 = fsub float %628, %593
  %651 = fsub float %629, %593
  br i1 %648, label %654, label %652
; <label>:652
  %653 = call float @dx.op.binary.f32(i32 35, float %647, float 0.000000e+00), !dx.precise !29
  br label %663
; <label>:654
  %655 = call float @dx.op.binary.f32(i32 36, float %628, float %629), !dx.precise !29
  %656 = call float @dx.op.binary.f32(i32 36, float %627, float %655), !dx.precise !29
  %657 = fadd float %656, 0x3EB0C6F7A0000000
  %658 = fcmp ogt float %593, %657
  %659 = fsub float %593, %656
  %660 = fdiv float %593, %659
  %661 = select i1 %658, float %660, float %647
  %662 = call float @dx.op.binary.f32(i32 36, float %647, float %661), !dx.precise !29
  br label %663
; <label>:663
  %664 = phi float [ %653, %652 ], [ %662, %654 ]
  %665 = fmul float %651, %664
  %666 = fmul float %650, %664
  %667 = fmul float %649, %664
  %668 = fadd float %593, %667
  %669 = fadd float %593, %666
  %670 = fadd float %593, %665
  %671 = call float @dx.op.binary.f32(i32 35, float %668, float 0.000000e+00), !dx.precise !29
  %672 = call float @dx.op.binary.f32(i32 35, float %669, float 0.000000e+00), !dx.precise !29
  %673 = call float @dx.op.binary.f32(i32 35, float %670, float 0.000000e+00), !dx.precise !29
  br label %674
; <label>:674
  %675 = phi float [ %671, %663 ], [ %627, %626 ]
  %676 = phi float [ %672, %663 ], [ %628, %626 ]
  %677 = phi float [ %673, %663 ], [ %629, %626 ]
  %678 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %675)
  br i1 %678, label %679, label %682
; <label>:679
  %680 = call float @dx.op.binary.f32(i32 35, float %675, float 0.000000e+00), !dx.precise !29
  %681 = call float @dx.op.binary.f32(i32 36, float %680, float 6.550400e+04), !dx.precise !29
  br label %682
; <label>:682
  %683 = phi float [ %681, %679 ], [ 0.000000e+00, %674 ]
  %684 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %676)
  br i1 %684, label %685, label %688
; <label>:685
  %686 = call float @dx.op.binary.f32(i32 35, float %676, float 0.000000e+00), !dx.precise !29
  %687 = call float @dx.op.binary.f32(i32 36, float %686, float 6.550400e+04), !dx.precise !29
  br label %688
; <label>:688
  %689 = phi float [ %687, %685 ], [ 0.000000e+00, %682 ]
  %690 = call i1 @dx.op.isSpecialFloat.f32(i32 10, float %677)
  br i1 %690, label %691, label %694
; <label>:691
  %692 = call float @dx.op.binary.f32(i32 35, float %677, float 0.000000e+00), !dx.precise !29
  %693 = call float @dx.op.binary.f32(i32 36, float %692, float 6.550400e+04), !dx.precise !29
  br label %694
; <label>:694
  %695 = phi float [ %496, %484 ], [ %683, %691 ], [ %683, %688 ]
  %696 = phi float [ %497, %484 ], [ %689, %691 ], [ %689, %688 ]
  %697 = phi float [ %498, %484 ], [ %693, %691 ], [ 0.000000e+00, %688 ]
  %698 = icmp eq i32 %27, 1
  br i1 %698, label %699, label %887
; <label>:699
  %700 = extractvalue %dx.types.CBufRet.f32 %19, 0
  %701 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %702 = extractvalue %dx.types.CBufRet.f32 %701, 2
  %703 = call float @dx.op.dot3.f32(i32 55, float %695, float %696, float %697, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %704 = call float @dx.op.binary.f32(i32 35, float %703, float 0.000000e+00), !dx.precise !29
  %705 = call float @dx.op.binary.f32(i32 35, float %704, float 0.000000e+00), !dx.precise !29
  %706 = fmul float %81, 0x3FE4CCCCC0000000
  %707 = fcmp ugt float %705, %706
  br i1 %707, label %708, label %727
; <label>:708
  %709 = fsub float %81, %706
  %710 = call float @dx.op.binary.f32(i32 35, float %709, float 0x3F1A36E2E0000000), !dx.precise !29
  %711 = fmul float %81, 2.500000e+00
  %712 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %711), !dx.precise !29
  %713 = fsub float %705, %706
  %714 = fdiv float %713, %710
  %715 = fsub float %712, %706
  %716 = fdiv float %715, %710
  %717 = call float @dx.op.binary.f32(i32 35, float %716, float 1.500000e+00), !dx.precise !29
  %718 = fmul float %717, %717
  %719 = fdiv float %714, %718
  %720 = fadd float %719, 1.000000e+00
  %721 = fmul float %714, %720
  %722 = fadd float %714, 1.000000e+00
  %723 = fdiv float %721, %722
  %724 = call float @dx.op.binary.f32(i32 36, float %723, float 1.000000e+00), !dx.precise !29
  %725 = fmul float %710, %724
  %726 = fadd float %706, %725
  br label %727
; <label>:727
  %728 = phi float [ %726, %708 ], [ %705, %699 ]
  %729 = fcmp ogt float %704, 0x3EB0C6F7A0000000
  br i1 %729, label %730, label %735
; <label>:730
  %731 = fdiv float %728, %704
  %732 = fmul float %695, %731
  %733 = fmul float %696, %731
  %734 = fmul float %697, %731
  br label %735
; <label>:735
  %736 = phi float [ %732, %730 ], [ 0.000000e+00, %727 ]
  %737 = phi float [ %733, %730 ], [ 0.000000e+00, %727 ]
  %738 = phi float [ %734, %730 ], [ 0.000000e+00, %727 ]
  %739 = call float @dx.op.binary.f32(i32 35, float %695, float 0.000000e+00), !dx.precise !29
  %740 = fcmp ugt float %739, %706
  br i1 %740, label %741, label %760
; <label>:741
  %742 = fsub float %81, %706
  %743 = call float @dx.op.binary.f32(i32 35, float %742, float 0x3F1A36E2E0000000), !dx.precise !29
  %744 = fmul float %81, 2.500000e+00
  %745 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %744), !dx.precise !29
  %746 = fsub float %739, %706
  %747 = fdiv float %746, %743
  %748 = fsub float %745, %706
  %749 = fdiv float %748, %743
  %750 = call float @dx.op.binary.f32(i32 35, float %749, float 1.500000e+00), !dx.precise !29
  %751 = fmul float %750, %750
  %752 = fdiv float %747, %751
  %753 = fadd float %752, 1.000000e+00
  %754 = fmul float %747, %753
  %755 = fadd float %747, 1.000000e+00
  %756 = fdiv float %754, %755
  %757 = call float @dx.op.binary.f32(i32 36, float %756, float 1.000000e+00), !dx.precise !29
  %758 = fmul float %743, %757
  %759 = fadd float %706, %758
  br label %760
; <label>:760
  %761 = phi float [ %759, %741 ], [ %739, %735 ]
  %762 = call float @dx.op.binary.f32(i32 35, float %696, float 0.000000e+00), !dx.precise !29
  %763 = fcmp ugt float %762, %706
  br i1 %763, label %764, label %783
; <label>:764
  %765 = fsub float %81, %706
  %766 = call float @dx.op.binary.f32(i32 35, float %765, float 0x3F1A36E2E0000000), !dx.precise !29
  %767 = fmul float %81, 2.500000e+00
  %768 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %767), !dx.precise !29
  %769 = fsub float %762, %706
  %770 = fdiv float %769, %766
  %771 = fsub float %768, %706
  %772 = fdiv float %771, %766
  %773 = call float @dx.op.binary.f32(i32 35, float %772, float 1.500000e+00), !dx.precise !29
  %774 = fmul float %773, %773
  %775 = fdiv float %770, %774
  %776 = fadd float %775, 1.000000e+00
  %777 = fmul float %770, %776
  %778 = fadd float %770, 1.000000e+00
  %779 = fdiv float %777, %778
  %780 = call float @dx.op.binary.f32(i32 36, float %779, float 1.000000e+00), !dx.precise !29
  %781 = fmul float %766, %780
  %782 = fadd float %706, %781
  br label %783
; <label>:783
  %784 = phi float [ %782, %764 ], [ %762, %760 ]
  %785 = call float @dx.op.binary.f32(i32 35, float %697, float 0.000000e+00), !dx.precise !29
  %786 = fcmp ugt float %785, %706
  br i1 %786, label %787, label %806
; <label>:787
  %788 = fsub float %81, %706
  %789 = call float @dx.op.binary.f32(i32 35, float %788, float 0x3F1A36E2E0000000), !dx.precise !29
  %790 = fmul float %81, 2.500000e+00
  %791 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %790), !dx.precise !29
  %792 = fsub float %785, %706
  %793 = fdiv float %792, %789
  %794 = fsub float %791, %706
  %795 = fdiv float %794, %789
  %796 = call float @dx.op.binary.f32(i32 35, float %795, float 1.500000e+00), !dx.precise !29
  %797 = fmul float %796, %796
  %798 = fdiv float %793, %797
  %799 = fadd float %798, 1.000000e+00
  %800 = fmul float %793, %799
  %801 = fadd float %793, 1.000000e+00
  %802 = fdiv float %800, %801
  %803 = call float @dx.op.binary.f32(i32 36, float %802, float 1.000000e+00), !dx.precise !29
  %804 = fmul float %789, %803
  %805 = fadd float %706, %804
  br label %806
; <label>:806
  %807 = phi float [ %805, %787 ], [ %785, %783 ]
  %808 = call float @dx.op.binary.f32(i32 35, float %737, float %738), !dx.precise !29
  %809 = call float @dx.op.binary.f32(i32 35, float %736, float %808), !dx.precise !29
  %810 = fcmp ogt float %809, %81
  %811 = fadd float %728, 0x3EB0C6F7A0000000
  %812 = fcmp ogt float %809, %811
  %813 = and i1 %810, %812
  br i1 %813, label %814, label %828
; <label>:814
  %815 = fsub float %81, %728
  %816 = fsub float %809, %728
  %817 = fdiv float %815, %816
  %818 = call float @dx.op.unary.f32(i32 7, float %817), !dx.precise !29
  %819 = fsub float %736, %728
  %820 = fsub float %737, %728
  %821 = fsub float %738, %728
  %822 = fmul float %819, %818
  %823 = fmul float %820, %818
  %824 = fmul float %821, %818
  %825 = fadd float %728, %822
  %826 = fadd float %728, %823
  %827 = fadd float %728, %824
  br label %828
; <label>:828
  %829 = phi float [ %825, %814 ], [ %736, %806 ]
  %830 = phi float [ %826, %814 ], [ %737, %806 ]
  %831 = phi float [ %827, %814 ], [ %738, %806 ]
  %832 = call float @dx.op.binary.f32(i32 35, float %829, float 0.000000e+00), !dx.precise !29
  %833 = call float @dx.op.binary.f32(i32 35, float %830, float 0.000000e+00), !dx.precise !29
  %834 = call float @dx.op.binary.f32(i32 35, float %831, float 0.000000e+00), !dx.precise !29
  %835 = call float @dx.op.binary.f32(i32 36, float %832, float %81), !dx.precise !29
  %836 = call float @dx.op.binary.f32(i32 36, float %833, float %81), !dx.precise !29
  %837 = call float @dx.op.binary.f32(i32 36, float %834, float %81), !dx.precise !29
  %838 = call float @dx.op.binary.f32(i32 35, float %761, float 0.000000e+00), !dx.precise !29
  %839 = call float @dx.op.binary.f32(i32 35, float %784, float 0.000000e+00), !dx.precise !29
  %840 = call float @dx.op.binary.f32(i32 35, float %807, float 0.000000e+00), !dx.precise !29
  %841 = call float @dx.op.binary.f32(i32 36, float %838, float %81), !dx.precise !29
  %842 = call float @dx.op.binary.f32(i32 36, float %839, float %81), !dx.precise !29
  %843 = call float @dx.op.binary.f32(i32 36, float %840, float %81), !dx.precise !29
  %844 = call float @dx.op.unary.f32(i32 7, float %700), !dx.precise !29
  %845 = fsub float %835, %841
  %846 = fsub float %836, %842
  %847 = fsub float %837, %843
  %848 = fmul float %845, %844
  %849 = fmul float %846, %844
  %850 = fmul float %844, %847
  %851 = fadd float %841, %848
  %852 = fadd float %842, %849
  %853 = fadd float %843, %850
  %854 = fcmp ogt float %702, 0x3F50624DE0000000
  %855 = fcmp ogt float %728, 0x3FC70A3D80000000
  %856 = and i1 %854, %855
  br i1 %856, label %857, label %877
; <label>:857
  %858 = call float @dx.op.dot3.f32(i32 55, float %851, float %852, float %853, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %859 = call float @dx.op.binary.f32(i32 35, float %858, float 0.000000e+00), !dx.precise !29
  %860 = fadd float %859, 0xBFC70A3D80000000
  %861 = fadd float %81, 0xBFC70A3D80000000
  %862 = call float @dx.op.binary.f32(i32 35, float %861, float 0x3FB99999A0000000), !dx.precise !29
  %863 = fdiv float %860, %862
  %864 = call float @dx.op.unary.f32(i32 7, float %863), !dx.precise !29
  %865 = fmul float %702, %864
  %866 = fmul float %864, %865
  %867 = call float @dx.op.unary.f32(i32 7, float %866), !dx.precise !29
  %868 = fsub float %859, %851
  %869 = fsub float %859, %852
  %870 = fsub float %859, %853
  %871 = fmul float %868, %867
  %872 = fmul float %869, %867
  %873 = fmul float %870, %867
  %874 = fadd float %851, %871
  %875 = fadd float %852, %872
  %876 = fadd float %853, %873
  br label %877
; <label>:877
  %878 = phi float [ %874, %857 ], [ %851, %828 ]
  %879 = phi float [ %875, %857 ], [ %852, %828 ]
  %880 = phi float [ %876, %857 ], [ %853, %828 ]
  %881 = call float @dx.op.binary.f32(i32 35, float %878, float 0.000000e+00), !dx.precise !29
  %882 = call float @dx.op.binary.f32(i32 35, float %879, float 0.000000e+00), !dx.precise !29
  %883 = call float @dx.op.binary.f32(i32 35, float %880, float 0.000000e+00), !dx.precise !29
  %884 = call float @dx.op.binary.f32(i32 36, float %881, float %81), !dx.precise !29
  %885 = call float @dx.op.binary.f32(i32 36, float %882, float %81), !dx.precise !29
  %886 = call float @dx.op.binary.f32(i32 36, float %883, float %81), !dx.precise !29
  br label %3963
; <label>:887
  %888 = icmp eq i32 %27, 2
  br i1 %888, label %889, label %1128
; <label>:889
  %890 = extractvalue %dx.types.CBufRet.f32 %19, 0
  %891 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %892 = extractvalue %dx.types.CBufRet.f32 %891, 2
  %893 = call float @dx.op.dot3.f32(i32 55, float %695, float %696, float %697, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %894 = call float @dx.op.binary.f32(i32 35, float %893, float 0.000000e+00), !dx.precise !29
  %895 = call float @dx.op.binary.f32(i32 35, float %894, float 0.000000e+00), !dx.precise !29
  %896 = fcmp ugt float %895, 0x3FC70A3D80000000
  br i1 %896, label %904, label %897
; <label>:897
  %898 = fdiv float %895, 0x3FC70A3D80000000
  %899 = call float @dx.op.binary.f32(i32 35, float %898, float 0.000000e+00), !dx.precise !29
  %900 = call float @dx.op.unary.f32(i32 23, float %899), !dx.precise !29
  %901 = fmul float %900, 0x3FF19999A0000000
  %902 = call float @dx.op.unary.f32(i32 21, float %901), !dx.precise !29
  %903 = fmul float %902, 0x3FC70A3D80000000
  br label %929
; <label>:904
  %905 = fadd float %895, 0xBFC70A3D80000000
  %906 = fmul float %905, 0x3FF19999A0000000
  %907 = fadd float %906, 0x3FC70A3D80000000
  %908 = fmul float %81, 0x3FDCCCCCC0000000
  %909 = fcmp ugt float %907, %908
  br i1 %909, label %910, label %929
; <label>:910
  %911 = fsub float %81, %908
  %912 = call float @dx.op.binary.f32(i32 35, float %911, float 0x3F1A36E2E0000000), !dx.precise !29
  %913 = fmul float %81, 3.000000e+00
  %914 = call float @dx.op.binary.f32(i32 35, float 1.200000e+01, float %913), !dx.precise !29
  %915 = fsub float %907, %908
  %916 = fdiv float %915, %912
  %917 = fsub float %914, %908
  %918 = fdiv float %917, %912
  %919 = call float @dx.op.binary.f32(i32 35, float %918, float 1.500000e+00), !dx.precise !29
  %920 = fmul float %919, %919
  %921 = fdiv float %916, %920
  %922 = fadd float %921, 1.000000e+00
  %923 = fmul float %916, %922
  %924 = fadd float %916, 1.000000e+00
  %925 = fdiv float %923, %924
  %926 = call float @dx.op.binary.f32(i32 36, float %925, float 1.000000e+00), !dx.precise !29
  %927 = fmul float %912, %926
  %928 = fadd float %908, %927
  br label %929
; <label>:929
  %930 = phi float [ %903, %897 ], [ %928, %910 ], [ %907, %904 ]
  %931 = fcmp ogt float %894, 0x3EB0C6F7A0000000
  br i1 %931, label %932, label %937
; <label>:932
  %933 = fdiv float %930, %894
  %934 = fmul float %695, %933
  %935 = fmul float %696, %933
  %936 = fmul float %697, %933
  br label %937
; <label>:937
  %938 = phi float [ %934, %932 ], [ 0.000000e+00, %929 ]
  %939 = phi float [ %935, %932 ], [ 0.000000e+00, %929 ]
  %940 = phi float [ %936, %932 ], [ 0.000000e+00, %929 ]
  %941 = call float @dx.op.binary.f32(i32 35, float %695, float 0.000000e+00), !dx.precise !29
  %942 = fcmp ugt float %941, 0x3FC70A3D80000000
  br i1 %942, label %950, label %943
; <label>:943
  %944 = fdiv float %941, 0x3FC70A3D80000000
  %945 = call float @dx.op.binary.f32(i32 35, float %944, float 0.000000e+00), !dx.precise !29
  %946 = call float @dx.op.unary.f32(i32 23, float %945), !dx.precise !29
  %947 = fmul float %946, 0x3FF19999A0000000
  %948 = call float @dx.op.unary.f32(i32 21, float %947), !dx.precise !29
  %949 = fmul float %948, 0x3FC70A3D80000000
  br label %975
; <label>:950
  %951 = fadd float %941, 0xBFC70A3D80000000
  %952 = fmul float %951, 0x3FF19999A0000000
  %953 = fadd float %952, 0x3FC70A3D80000000
  %954 = fmul float %81, 0x3FDCCCCCC0000000
  %955 = fcmp ugt float %953, %954
  br i1 %955, label %956, label %975
; <label>:956
  %957 = fsub float %81, %954
  %958 = call float @dx.op.binary.f32(i32 35, float %957, float 0x3F1A36E2E0000000), !dx.precise !29
  %959 = fmul float %81, 3.000000e+00
  %960 = call float @dx.op.binary.f32(i32 35, float 1.200000e+01, float %959), !dx.precise !29
  %961 = fsub float %953, %954
  %962 = fdiv float %961, %958
  %963 = fsub float %960, %954
  %964 = fdiv float %963, %958
  %965 = call float @dx.op.binary.f32(i32 35, float %964, float 1.500000e+00), !dx.precise !29
  %966 = fmul float %965, %965
  %967 = fdiv float %962, %966
  %968 = fadd float %967, 1.000000e+00
  %969 = fmul float %962, %968
  %970 = fadd float %962, 1.000000e+00
  %971 = fdiv float %969, %970
  %972 = call float @dx.op.binary.f32(i32 36, float %971, float 1.000000e+00), !dx.precise !29
  %973 = fmul float %958, %972
  %974 = fadd float %954, %973
  br label %975
; <label>:975
  %976 = phi float [ %949, %943 ], [ %974, %956 ], [ %953, %950 ]
  %977 = call float @dx.op.binary.f32(i32 35, float %696, float 0.000000e+00), !dx.precise !29
  %978 = fcmp ugt float %977, 0x3FC70A3D80000000
  br i1 %978, label %986, label %979
; <label>:979
  %980 = fdiv float %977, 0x3FC70A3D80000000
  %981 = call float @dx.op.binary.f32(i32 35, float %980, float 0.000000e+00), !dx.precise !29
  %982 = call float @dx.op.unary.f32(i32 23, float %981), !dx.precise !29
  %983 = fmul float %982, 0x3FF19999A0000000
  %984 = call float @dx.op.unary.f32(i32 21, float %983), !dx.precise !29
  %985 = fmul float %984, 0x3FC70A3D80000000
  br label %1011
; <label>:986
  %987 = fadd float %977, 0xBFC70A3D80000000
  %988 = fmul float %987, 0x3FF19999A0000000
  %989 = fadd float %988, 0x3FC70A3D80000000
  %990 = fmul float %81, 0x3FDCCCCCC0000000
  %991 = fcmp ugt float %989, %990
  br i1 %991, label %992, label %1011
; <label>:992
  %993 = fsub float %81, %990
  %994 = call float @dx.op.binary.f32(i32 35, float %993, float 0x3F1A36E2E0000000), !dx.precise !29
  %995 = fmul float %81, 3.000000e+00
  %996 = call float @dx.op.binary.f32(i32 35, float 1.200000e+01, float %995), !dx.precise !29
  %997 = fsub float %989, %990
  %998 = fdiv float %997, %994
  %999 = fsub float %996, %990
  %1000 = fdiv float %999, %994
  %1001 = call float @dx.op.binary.f32(i32 35, float %1000, float 1.500000e+00), !dx.precise !29
  %1002 = fmul float %1001, %1001
  %1003 = fdiv float %998, %1002
  %1004 = fadd float %1003, 1.000000e+00
  %1005 = fmul float %998, %1004
  %1006 = fadd float %998, 1.000000e+00
  %1007 = fdiv float %1005, %1006
  %1008 = call float @dx.op.binary.f32(i32 36, float %1007, float 1.000000e+00), !dx.precise !29
  %1009 = fmul float %994, %1008
  %1010 = fadd float %990, %1009
  br label %1011
; <label>:1011
  %1012 = phi float [ %985, %979 ], [ %1010, %992 ], [ %989, %986 ]
  %1013 = call float @dx.op.binary.f32(i32 35, float %697, float 0.000000e+00), !dx.precise !29
  %1014 = fcmp ugt float %1013, 0x3FC70A3D80000000
  br i1 %1014, label %1022, label %1015
; <label>:1015
  %1016 = fdiv float %1013, 0x3FC70A3D80000000
  %1017 = call float @dx.op.binary.f32(i32 35, float %1016, float 0.000000e+00), !dx.precise !29
  %1018 = call float @dx.op.unary.f32(i32 23, float %1017), !dx.precise !29
  %1019 = fmul float %1018, 0x3FF19999A0000000
  %1020 = call float @dx.op.unary.f32(i32 21, float %1019), !dx.precise !29
  %1021 = fmul float %1020, 0x3FC70A3D80000000
  br label %1047
; <label>:1022
  %1023 = fadd float %1013, 0xBFC70A3D80000000
  %1024 = fmul float %1023, 0x3FF19999A0000000
  %1025 = fadd float %1024, 0x3FC70A3D80000000
  %1026 = fmul float %81, 0x3FDCCCCCC0000000
  %1027 = fcmp ugt float %1025, %1026
  br i1 %1027, label %1028, label %1047
; <label>:1028
  %1029 = fsub float %81, %1026
  %1030 = call float @dx.op.binary.f32(i32 35, float %1029, float 0x3F1A36E2E0000000), !dx.precise !29
  %1031 = fmul float %81, 3.000000e+00
  %1032 = call float @dx.op.binary.f32(i32 35, float 1.200000e+01, float %1031), !dx.precise !29
  %1033 = fsub float %1025, %1026
  %1034 = fdiv float %1033, %1030
  %1035 = fsub float %1032, %1026
  %1036 = fdiv float %1035, %1030
  %1037 = call float @dx.op.binary.f32(i32 35, float %1036, float 1.500000e+00), !dx.precise !29
  %1038 = fmul float %1037, %1037
  %1039 = fdiv float %1034, %1038
  %1040 = fadd float %1039, 1.000000e+00
  %1041 = fmul float %1034, %1040
  %1042 = fadd float %1034, 1.000000e+00
  %1043 = fdiv float %1041, %1042
  %1044 = call float @dx.op.binary.f32(i32 36, float %1043, float 1.000000e+00), !dx.precise !29
  %1045 = fmul float %1030, %1044
  %1046 = fadd float %1026, %1045
  br label %1047
; <label>:1047
  %1048 = phi float [ %1021, %1015 ], [ %1046, %1028 ], [ %1025, %1022 ]
  %1049 = call float @dx.op.binary.f32(i32 35, float %939, float %940), !dx.precise !29
  %1050 = call float @dx.op.binary.f32(i32 35, float %938, float %1049), !dx.precise !29
  %1051 = fcmp ogt float %1050, %81
  %1052 = fadd float %930, 0x3EB0C6F7A0000000
  %1053 = fcmp ogt float %1050, %1052
  %1054 = and i1 %1051, %1053
  br i1 %1054, label %1055, label %1069
; <label>:1055
  %1056 = fsub float %81, %930
  %1057 = fsub float %1050, %930
  %1058 = fdiv float %1056, %1057
  %1059 = call float @dx.op.unary.f32(i32 7, float %1058), !dx.precise !29
  %1060 = fsub float %938, %930
  %1061 = fsub float %939, %930
  %1062 = fsub float %940, %930
  %1063 = fmul float %1060, %1059
  %1064 = fmul float %1061, %1059
  %1065 = fmul float %1062, %1059
  %1066 = fadd float %930, %1063
  %1067 = fadd float %930, %1064
  %1068 = fadd float %930, %1065
  br label %1069
; <label>:1069
  %1070 = phi float [ %1066, %1055 ], [ %938, %1047 ]
  %1071 = phi float [ %1067, %1055 ], [ %939, %1047 ]
  %1072 = phi float [ %1068, %1055 ], [ %940, %1047 ]
  %1073 = call float @dx.op.binary.f32(i32 35, float %1070, float 0.000000e+00), !dx.precise !29
  %1074 = call float @dx.op.binary.f32(i32 35, float %1071, float 0.000000e+00), !dx.precise !29
  %1075 = call float @dx.op.binary.f32(i32 35, float %1072, float 0.000000e+00), !dx.precise !29
  %1076 = call float @dx.op.binary.f32(i32 36, float %1073, float %81), !dx.precise !29
  %1077 = call float @dx.op.binary.f32(i32 36, float %1074, float %81), !dx.precise !29
  %1078 = call float @dx.op.binary.f32(i32 36, float %1075, float %81), !dx.precise !29
  %1079 = call float @dx.op.binary.f32(i32 35, float %976, float 0.000000e+00), !dx.precise !29
  %1080 = call float @dx.op.binary.f32(i32 35, float %1012, float 0.000000e+00), !dx.precise !29
  %1081 = call float @dx.op.binary.f32(i32 35, float %1048, float 0.000000e+00), !dx.precise !29
  %1082 = call float @dx.op.binary.f32(i32 36, float %1079, float %81), !dx.precise !29
  %1083 = call float @dx.op.binary.f32(i32 36, float %1080, float %81), !dx.precise !29
  %1084 = call float @dx.op.binary.f32(i32 36, float %1081, float %81), !dx.precise !29
  %1085 = call float @dx.op.unary.f32(i32 7, float %890), !dx.precise !29
  %1086 = fsub float %1076, %1082
  %1087 = fsub float %1077, %1083
  %1088 = fsub float %1078, %1084
  %1089 = fmul float %1086, %1085
  %1090 = fmul float %1087, %1085
  %1091 = fmul float %1085, %1088
  %1092 = fadd float %1082, %1089
  %1093 = fadd float %1083, %1090
  %1094 = fadd float %1084, %1091
  %1095 = fcmp ogt float %892, 0x3F50624DE0000000
  %1096 = fcmp ogt float %930, 0x3FC70A3D80000000
  %1097 = and i1 %1095, %1096
  br i1 %1097, label %1098, label %1118
; <label>:1098
  %1099 = call float @dx.op.dot3.f32(i32 55, float %1092, float %1093, float %1094, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %1100 = call float @dx.op.binary.f32(i32 35, float %1099, float 0.000000e+00), !dx.precise !29
  %1101 = fadd float %1100, 0xBFC70A3D80000000
  %1102 = fadd float %81, 0xBFC70A3D80000000
  %1103 = call float @dx.op.binary.f32(i32 35, float %1102, float 0x3FB99999A0000000), !dx.precise !29
  %1104 = fdiv float %1101, %1103
  %1105 = call float @dx.op.unary.f32(i32 7, float %1104), !dx.precise !29
  %1106 = fmul float %892, %1105
  %1107 = fmul float %1105, %1106
  %1108 = call float @dx.op.unary.f32(i32 7, float %1107), !dx.precise !29
  %1109 = fsub float %1100, %1092
  %1110 = fsub float %1100, %1093
  %1111 = fsub float %1100, %1094
  %1112 = fmul float %1109, %1108
  %1113 = fmul float %1110, %1108
  %1114 = fmul float %1111, %1108
  %1115 = fadd float %1092, %1112
  %1116 = fadd float %1093, %1113
  %1117 = fadd float %1094, %1114
  br label %1118
; <label>:1118
  %1119 = phi float [ %1115, %1098 ], [ %1092, %1069 ]
  %1120 = phi float [ %1116, %1098 ], [ %1093, %1069 ]
  %1121 = phi float [ %1117, %1098 ], [ %1094, %1069 ]
  %1122 = call float @dx.op.binary.f32(i32 35, float %1119, float 0.000000e+00), !dx.precise !29
  %1123 = call float @dx.op.binary.f32(i32 35, float %1120, float 0.000000e+00), !dx.precise !29
  %1124 = call float @dx.op.binary.f32(i32 35, float %1121, float 0.000000e+00), !dx.precise !29
  %1125 = call float @dx.op.binary.f32(i32 36, float %1122, float %81), !dx.precise !29
  %1126 = call float @dx.op.binary.f32(i32 36, float %1123, float %81), !dx.precise !29
  %1127 = call float @dx.op.binary.f32(i32 36, float %1124, float %81), !dx.precise !29
  br label %3963
; <label>:1128
  %1129 = icmp eq i32 %27, 3
  br i1 %1129, label %1130, label %1286
; <label>:1130
  %1131 = extractvalue %dx.types.CBufRet.f32 %19, 0
  %1132 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %1133 = extractvalue %dx.types.CBufRet.f32 %1132, 2
  %1134 = call float @dx.op.dot3.f32(i32 55, float %695, float %696, float %697, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %1135 = call float @dx.op.binary.f32(i32 35, float %1134, float 0.000000e+00), !dx.precise !29
  %1136 = call float @dx.op.binary.f32(i32 35, float %1135, float 0.000000e+00), !dx.precise !29
  %1137 = fmul float %81, 5.000000e-01
  %1138 = fcmp ugt float %1136, %1137
  br i1 %1138, label %1139, label %1150
; <label>:1139
  %1140 = fsub float %81, %1137
  %1141 = call float @dx.op.binary.f32(i32 35, float %1140, float 0x3F1A36E2E0000000), !dx.precise !29
  %1142 = fsub float %1136, %1137
  %1143 = fsub float -0.000000e+00, %1142
  %1144 = fdiv float %1143, %1141
  %1145 = fmul float %1144, 0x3FF7154760000000
  %1146 = call float @dx.op.unary.f32(i32 21, float %1145), !dx.precise !29
  %1147 = fsub float 1.000000e+00, %1146
  %1148 = fmul float %1141, %1147
  %1149 = fadd float %1137, %1148
  br label %1150
; <label>:1150
  %1151 = phi float [ %1149, %1139 ], [ %1136, %1130 ]
  %1152 = fcmp ogt float %1135, 0x3EB0C6F7A0000000
  br i1 %1152, label %1153, label %1158
; <label>:1153
  %1154 = fdiv float %1151, %1135
  %1155 = fmul float %695, %1154
  %1156 = fmul float %696, %1154
  %1157 = fmul float %697, %1154
  br label %1158
; <label>:1158
  %1159 = phi float [ %1155, %1153 ], [ 0.000000e+00, %1150 ]
  %1160 = phi float [ %1156, %1153 ], [ 0.000000e+00, %1150 ]
  %1161 = phi float [ %1157, %1153 ], [ 0.000000e+00, %1150 ]
  %1162 = call float @dx.op.binary.f32(i32 35, float %695, float 0.000000e+00), !dx.precise !29
  %1163 = fcmp ugt float %1162, %1137
  br i1 %1163, label %1164, label %1175
; <label>:1164
  %1165 = fsub float %81, %1137
  %1166 = call float @dx.op.binary.f32(i32 35, float %1165, float 0x3F1A36E2E0000000), !dx.precise !29
  %1167 = fsub float %1162, %1137
  %1168 = fsub float -0.000000e+00, %1167
  %1169 = fdiv float %1168, %1166
  %1170 = fmul float %1169, 0x3FF7154760000000
  %1171 = call float @dx.op.unary.f32(i32 21, float %1170), !dx.precise !29
  %1172 = fsub float 1.000000e+00, %1171
  %1173 = fmul float %1166, %1172
  %1174 = fadd float %1137, %1173
  br label %1175
; <label>:1175
  %1176 = phi float [ %1174, %1164 ], [ %1162, %1158 ]
  %1177 = call float @dx.op.binary.f32(i32 35, float %696, float 0.000000e+00), !dx.precise !29
  %1178 = fcmp ugt float %1177, %1137
  br i1 %1178, label %1179, label %1190
; <label>:1179
  %1180 = fsub float %81, %1137
  %1181 = call float @dx.op.binary.f32(i32 35, float %1180, float 0x3F1A36E2E0000000), !dx.precise !29
  %1182 = fsub float %1177, %1137
  %1183 = fsub float -0.000000e+00, %1182
  %1184 = fdiv float %1183, %1181
  %1185 = fmul float %1184, 0x3FF7154760000000
  %1186 = call float @dx.op.unary.f32(i32 21, float %1185), !dx.precise !29
  %1187 = fsub float 1.000000e+00, %1186
  %1188 = fmul float %1181, %1187
  %1189 = fadd float %1137, %1188
  br label %1190
; <label>:1190
  %1191 = phi float [ %1189, %1179 ], [ %1177, %1175 ]
  %1192 = call float @dx.op.binary.f32(i32 35, float %697, float 0.000000e+00), !dx.precise !29
  %1193 = fcmp ugt float %1192, %1137
  br i1 %1193, label %1194, label %1205
; <label>:1194
  %1195 = fsub float %81, %1137
  %1196 = call float @dx.op.binary.f32(i32 35, float %1195, float 0x3F1A36E2E0000000), !dx.precise !29
  %1197 = fsub float %1192, %1137
  %1198 = fsub float -0.000000e+00, %1197
  %1199 = fdiv float %1198, %1196
  %1200 = fmul float %1199, 0x3FF7154760000000
  %1201 = call float @dx.op.unary.f32(i32 21, float %1200), !dx.precise !29
  %1202 = fsub float 1.000000e+00, %1201
  %1203 = fmul float %1196, %1202
  %1204 = fadd float %1137, %1203
  br label %1205
; <label>:1205
  %1206 = phi float [ %1204, %1194 ], [ %1192, %1190 ]
  %1207 = call float @dx.op.binary.f32(i32 35, float %1160, float %1161), !dx.precise !29
  %1208 = call float @dx.op.binary.f32(i32 35, float %1159, float %1207), !dx.precise !29
  %1209 = fcmp ogt float %1208, %81
  %1210 = fadd float %1151, 0x3EB0C6F7A0000000
  %1211 = fcmp ogt float %1208, %1210
  %1212 = and i1 %1209, %1211
  br i1 %1212, label %1213, label %1227
; <label>:1213
  %1214 = fsub float %81, %1151
  %1215 = fsub float %1208, %1151
  %1216 = fdiv float %1214, %1215
  %1217 = call float @dx.op.unary.f32(i32 7, float %1216), !dx.precise !29
  %1218 = fsub float %1159, %1151
  %1219 = fsub float %1160, %1151
  %1220 = fsub float %1161, %1151
  %1221 = fmul float %1218, %1217
  %1222 = fmul float %1219, %1217
  %1223 = fmul float %1220, %1217
  %1224 = fadd float %1151, %1221
  %1225 = fadd float %1151, %1222
  %1226 = fadd float %1151, %1223
  br label %1227
; <label>:1227
  %1228 = phi float [ %1224, %1213 ], [ %1159, %1205 ]
  %1229 = phi float [ %1225, %1213 ], [ %1160, %1205 ]
  %1230 = phi float [ %1226, %1213 ], [ %1161, %1205 ]
  %1231 = call float @dx.op.binary.f32(i32 35, float %1228, float 0.000000e+00), !dx.precise !29
  %1232 = call float @dx.op.binary.f32(i32 35, float %1229, float 0.000000e+00), !dx.precise !29
  %1233 = call float @dx.op.binary.f32(i32 35, float %1230, float 0.000000e+00), !dx.precise !29
  %1234 = call float @dx.op.binary.f32(i32 36, float %1231, float %81), !dx.precise !29
  %1235 = call float @dx.op.binary.f32(i32 36, float %1232, float %81), !dx.precise !29
  %1236 = call float @dx.op.binary.f32(i32 36, float %1233, float %81), !dx.precise !29
  %1237 = call float @dx.op.binary.f32(i32 35, float %1176, float 0.000000e+00), !dx.precise !29
  %1238 = call float @dx.op.binary.f32(i32 35, float %1191, float 0.000000e+00), !dx.precise !29
  %1239 = call float @dx.op.binary.f32(i32 35, float %1206, float 0.000000e+00), !dx.precise !29
  %1240 = call float @dx.op.binary.f32(i32 36, float %1237, float %81), !dx.precise !29
  %1241 = call float @dx.op.binary.f32(i32 36, float %1238, float %81), !dx.precise !29
  %1242 = call float @dx.op.binary.f32(i32 36, float %1239, float %81), !dx.precise !29
  %1243 = call float @dx.op.unary.f32(i32 7, float %1131), !dx.precise !29
  %1244 = fsub float %1234, %1240
  %1245 = fsub float %1235, %1241
  %1246 = fsub float %1236, %1242
  %1247 = fmul float %1244, %1243
  %1248 = fmul float %1245, %1243
  %1249 = fmul float %1243, %1246
  %1250 = fadd float %1240, %1247
  %1251 = fadd float %1241, %1248
  %1252 = fadd float %1242, %1249
  %1253 = fcmp ogt float %1133, 0x3F50624DE0000000
  %1254 = fcmp ogt float %1151, 0x3FC70A3D80000000
  %1255 = and i1 %1253, %1254
  br i1 %1255, label %1256, label %1276
; <label>:1256
  %1257 = call float @dx.op.dot3.f32(i32 55, float %1250, float %1251, float %1252, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %1258 = call float @dx.op.binary.f32(i32 35, float %1257, float 0.000000e+00), !dx.precise !29
  %1259 = fadd float %1258, 0xBFC70A3D80000000
  %1260 = fadd float %81, 0xBFC70A3D80000000
  %1261 = call float @dx.op.binary.f32(i32 35, float %1260, float 0x3FB99999A0000000), !dx.precise !29
  %1262 = fdiv float %1259, %1261
  %1263 = call float @dx.op.unary.f32(i32 7, float %1262), !dx.precise !29
  %1264 = fmul float %1133, %1263
  %1265 = fmul float %1263, %1264
  %1266 = call float @dx.op.unary.f32(i32 7, float %1265), !dx.precise !29
  %1267 = fsub float %1258, %1250
  %1268 = fsub float %1258, %1251
  %1269 = fsub float %1258, %1252
  %1270 = fmul float %1267, %1266
  %1271 = fmul float %1268, %1266
  %1272 = fmul float %1269, %1266
  %1273 = fadd float %1250, %1270
  %1274 = fadd float %1251, %1271
  %1275 = fadd float %1252, %1272
  br label %1276
; <label>:1276
  %1277 = phi float [ %1273, %1256 ], [ %1250, %1227 ]
  %1278 = phi float [ %1274, %1256 ], [ %1251, %1227 ]
  %1279 = phi float [ %1275, %1256 ], [ %1252, %1227 ]
  %1280 = call float @dx.op.binary.f32(i32 35, float %1277, float 0.000000e+00), !dx.precise !29
  %1281 = call float @dx.op.binary.f32(i32 35, float %1278, float 0.000000e+00), !dx.precise !29
  %1282 = call float @dx.op.binary.f32(i32 35, float %1279, float 0.000000e+00), !dx.precise !29
  %1283 = call float @dx.op.binary.f32(i32 36, float %1280, float %81), !dx.precise !29
  %1284 = call float @dx.op.binary.f32(i32 36, float %1281, float %81), !dx.precise !29
  %1285 = call float @dx.op.binary.f32(i32 36, float %1282, float %81), !dx.precise !29
  br label %3963
; <label>:1286
  %1287 = icmp ult i32 %499, 2
  br i1 %1287, label %1288, label %3774
; <label>:1288
  %1289 = fmul float %100, 0x3FFB47E380000000
  %1290 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE3E5B8A0000000, float %101, float %1289), !dx.precise !29
  %1291 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB5507420000000, float %102, float %1290), !dx.precise !29
  %1292 = fmul float %100, 0xBFC0AC3E00000000
  %1293 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF240BC80000000, float %101, float %1292), !dx.precise !29
  %1294 = call float @dx.op.tertiary.f32(i32 46, float 0xBF859A5B60000000, float %102, float %1293), !dx.precise !29
  %1295 = fmul float %100, 0xBF98945600000000
  %1296 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0820E20000000, float %101, float %1295), !dx.precise !29
  %1297 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2729320000000, float %102, float %1296), !dx.precise !29
  %1298 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 5)
  %1299 = extractvalue %dx.types.CBufRet.f32 %1298, 3
  %1300 = fcmp ogt float %1299, 5.000000e-01
  br i1 %1300, label %1301, label %1859
; <label>:1301
  %1302 = call float @dx.op.binary.f32(i32 35, float %381, float 0x3EB0C6F7A0000000), !dx.precise !29
  %1303 = fdiv float %450, %1302
  %1304 = fmul float %367, %1303
  %1305 = fmul float %373, %1303
  %1306 = fmul float %379, %1303
  %1307 = fmul float %1304, 0x3FFB47E380000000
  %1308 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE3E5B8A0000000, float %1305, float %1307), !dx.precise !29
  %1309 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB5507420000000, float %1306, float %1308), !dx.precise !29
  %1310 = fmul float %1304, 0xBFC0AC3E00000000
  %1311 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF240BC80000000, float %1305, float %1310), !dx.precise !29
  %1312 = call float @dx.op.tertiary.f32(i32 46, float 0xBF859A5B60000000, float %1306, float %1311), !dx.precise !29
  %1313 = fmul float %1304, 0xBF98945600000000
  %1314 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0820E20000000, float %1305, float %1313), !dx.precise !29
  %1315 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2729320000000, float %1306, float %1314), !dx.precise !29
  %1316 = call float @dx.op.binary.f32(i32 35, float %447, float 1.000000e+00), !dx.precise !29
  %1317 = fmul float %1316, 1.000000e+02
  %1318 = fdiv float %1317, 1.000000e+02
  %1319 = call float @dx.op.dot3.f32(i32 55, float %1309, float %1312, float %1315, float 0x3FCB37C140000000, float 0x3FE6E2A960000000, float 0x3FB27B3220000000), !dx.precise !29
  %1320 = fadd float %1318, 0.000000e+00
  %1321 = fmul float %1318, %1320
  %1322 = call float @dx.op.unary.f32(i32 24, float %1321), !dx.precise !29
  %1323 = fadd float %1318, %1322
  %1324 = fmul float %1323, 5.000000e-01
  %1325 = call float @dx.op.unary.f32(i32 23, float %1318), !dx.precise !29
  %1326 = fmul float %1325, 0x3FE62E4300000000
  %1327 = fdiv float %1326, 0x40126BB1C0000000
  %1328 = fmul float %1327, 1.280000e+02
  %1329 = fadd float %1328, 1.280000e+02
  %1330 = fdiv float %1329, %1324
  %1331 = fadd float %1330, 1.000000e+00
  %1332 = fdiv float %1330, %1331
  %1333 = call float @dx.op.unary.f32(i32 23, float %1332), !dx.precise !29
  %1334 = call float @dx.op.unary.f32(i32 21, float %1333), !dx.precise !29
  %1335 = fdiv float %1324, %1334
  %1336 = fdiv float %1326, 0x3FE62E4300000000
  %1337 = fmul float %1336, 0.000000e+00
  %1338 = fadd float %1337, 1.000000e+00
  %1339 = fmul float %1338, 0x3FC70A3D80000000
  %1340 = fadd float %1339, 0.000000e+00
  %1341 = fmul float %1339, %1340
  %1342 = call float @dx.op.unary.f32(i32 24, float %1341), !dx.precise !29
  %1343 = fadd float %1342, %1339
  %1344 = fmul float %1343, 5.000000e-01
  %1345 = fdiv float %1344, %1335
  %1346 = call float @dx.op.unary.f32(i32 23, float %1345), !dx.precise !29
  %1347 = call float @dx.op.unary.f32(i32 21, float %1346), !dx.precise !29
  %1348 = fmul float %1324, %1347
  %1349 = fsub float -0.000000e+00, %1348
  %1350 = fadd float %1347, -1.000000e+00
  %1351 = fdiv float %1349, %1350
  %1352 = fdiv float 0x3FC70A3D80000000, %1351
  %1353 = fmul float %1324, %1352
  %1354 = fadd float %1330, %1352
  %1355 = fdiv float %1330, %1354
  %1356 = call float @dx.op.unary.f32(i32 23, float %1355), !dx.precise !29
  %1357 = call float @dx.op.unary.f32(i32 21, float %1356), !dx.precise !29
  %1358 = fdiv float %1324, %1357
  %1359 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1319), !dx.precise !29
  %1360 = fadd float %1319, %1353
  %1361 = fdiv float %1359, %1360
  %1362 = call float @dx.op.unary.f32(i32 23, float %1361), !dx.precise !29
  %1363 = call float @dx.op.unary.f32(i32 21, float %1362), !dx.precise !29
  %1364 = fmul float %1358, %1363
  %1365 = fmul float %1364, %1364
  %1366 = fadd float %1364, 0.000000e+00
  %1367 = fdiv float %1365, %1366
  %1368 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1367), !dx.precise !29
  %1369 = call float @dx.op.binary.f32(i32 35, float %1368, float 0.000000e+00), !dx.precise !29
  %1370 = call float @dx.op.binary.f32(i32 36, float %1369, float %1318), !dx.precise !29
  %1371 = fcmp ogt float %1319, 0.000000e+00
  %1372 = fdiv float %1370, %1319
  %1373 = select i1 %1371, float %1372, float 0.000000e+00
  %1374 = fmul float %1309, %1373
  %1375 = fmul float %1312, %1373
  %1376 = fmul float %1315, %1373
  %1377 = fmul float %1374, 0x3FE39E7E80000000
  %1378 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD5BABF40000000, float %1375, float %1377), !dx.precise !29
  %1379 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA8421EA0000000, float %1376, float %1378), !dx.precise !29
  %1380 = fmul float %1374, 0x3FB1F83740000000
  %1381 = call float @dx.op.tertiary.f32(i32 46, float 0x3FED52C560000000, float %1375, float %1380), !dx.precise !29
  %1382 = call float @dx.op.tertiary.f32(i32 46, float 0x3F8B8CEE60000000, float %1376, float %1381), !dx.precise !29
  %1383 = fmul float %1374, 0x3F951C4100000000
  %1384 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC0CC3C0000000, float %1375, float %1383), !dx.precise !29
  %1385 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEBD58580000000, float %1376, float %1384), !dx.precise !29
  %1386 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1379), !dx.precise !29
  %1387 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1382), !dx.precise !29
  %1388 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1385), !dx.precise !29
  %1389 = fmul float %1386, 0x3FFB47E380000000
  %1390 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE3E5B8A0000000, float %1387, float %1389), !dx.precise !29
  %1391 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB5507420000000, float %1388, float %1390), !dx.precise !29
  %1392 = fmul float %1386, 0xBFC0AC3E00000000
  %1393 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF240BC80000000, float %1387, float %1392), !dx.precise !29
  %1394 = call float @dx.op.tertiary.f32(i32 46, float 0xBF859A5B60000000, float %1388, float %1393), !dx.precise !29
  %1395 = fmul float %1386, 0xBF98945600000000
  %1396 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0820E20000000, float %1387, float %1395), !dx.precise !29
  %1397 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2729320000000, float %1388, float %1396), !dx.precise !29
  %1398 = call float @dx.op.binary.f32(i32 36, float %1391, float %1318), !dx.precise !29
  %1399 = call float @dx.op.binary.f32(i32 36, float %1394, float %1318), !dx.precise !29
  %1400 = call float @dx.op.binary.f32(i32 36, float %1397, float %1318), !dx.precise !29
  %1401 = extractvalue %dx.types.CBufRet.f32 %1298, 0
  %1402 = fcmp ogt float %1401, 0.000000e+00
  br i1 %1402, label %1410, label %1403
; <label>:1403
  %1404 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 5)
  %1405 = extractvalue %dx.types.CBufRet.f32 %1404, 2
  %1406 = fcmp ogt float %1405, 0.000000e+00
  %1407 = extractvalue %dx.types.CBufRet.f32 %1404, 1
  %1408 = fcmp ogt float %1407, 0.000000e+00
  %1409 = or i1 %1406, %1408
  br i1 %1409, label %1410, label %1667
; <label>:1410
  %1411 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 5)
  %1412 = extractvalue %dx.types.CBufRet.f32 %1411, 1
  %1413 = extractvalue %dx.types.CBufRet.f32 %1411, 2
  %1414 = extractvalue %dx.types.CBufRet.f32 %1411, 0
  %1415 = call float @dx.op.dot3.f32(i32 55, float %1291, float %1294, float %1297, float 0x3FCB37C140000000, float 0x3FE6E2A960000000, float 0x3FB27B3220000000), !dx.precise !29
  %1416 = fdiv float %1415, %1319
  %1417 = fdiv float %1319, 0x3F947AE140000000
  %1418 = call float @dx.op.unary.f32(i32 7, float %1417), !dx.precise !29
  %1419 = fsub float 1.000000e+00, %1416
  %1420 = fmul float %1419, %1418
  %1421 = fadd float %1416, %1420
  %1422 = fmul float %1309, %1421
  %1423 = fmul float %1312, %1421
  %1424 = fmul float %1315, %1421
  %1425 = fmul float %1291, 0x3FD3600E20000000
  %1426 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE39373E0000000, float %1294, float %1425), !dx.precise !29
  %1427 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB7218700000000, float %1297, float %1426), !dx.precise !29
  %1428 = fmul float %1291, 0x3FC4BF3BC0000000
  %1429 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6D85BC0000000, float %1294, float %1428), !dx.precise !29
  %1430 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBFAB49E0000000, float %1297, float %1429), !dx.precise !29
  %1431 = fmul float %1291, 0x3FA41D4100000000
  %1432 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC1EE7100000000, float %1294, float %1431), !dx.precise !29
  %1433 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9FDD780000000, float %1297, float %1432), !dx.precise !29
  %1434 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1427), !dx.precise !29
  %1435 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1430), !dx.precise !29
  %1436 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1433), !dx.precise !29
  %1437 = fmul float %1434, 0x3F847AE140000000
  %1438 = fmul float %1435, 0x3F847AE140000000
  %1439 = fmul float %1436, 0x3F847AE140000000
  %1440 = call float @dx.op.unary.f32(i32 23, float %1437), !dx.precise !29
  %1441 = call float @dx.op.unary.f32(i32 23, float %1438), !dx.precise !29
  %1442 = call float @dx.op.unary.f32(i32 23, float %1439), !dx.precise !29
  %1443 = fmul float %1440, 0x3FC4640000000000
  %1444 = fmul float %1441, 0x3FC4640000000000
  %1445 = fmul float %1442, 0x3FC4640000000000
  %1446 = call float @dx.op.unary.f32(i32 21, float %1443), !dx.precise !29
  %1447 = call float @dx.op.unary.f32(i32 21, float %1444), !dx.precise !29
  %1448 = call float @dx.op.unary.f32(i32 21, float %1445), !dx.precise !29
  %1449 = fmul float %1446, 0x4032DA0000000000
  %1450 = fmul float %1447, 0x4032DA0000000000
  %1451 = fmul float %1448, 0x4032DA0000000000
  %1452 = fadd float %1449, 8.359375e-01
  %1453 = fadd float %1450, 8.359375e-01
  %1454 = fadd float %1451, 8.359375e-01
  %1455 = fmul float %1446, 1.868750e+01
  %1456 = fmul float %1447, 1.868750e+01
  %1457 = fmul float %1448, 1.868750e+01
  %1458 = fadd float %1455, 1.000000e+00
  %1459 = fadd float %1456, 1.000000e+00
  %1460 = fadd float %1457, 1.000000e+00
  %1461 = fdiv float %1452, %1458
  %1462 = fdiv float %1453, %1459
  %1463 = fdiv float %1454, %1460
  %1464 = call float @dx.op.unary.f32(i32 23, float %1461), !dx.precise !29
  %1465 = call float @dx.op.unary.f32(i32 23, float %1462), !dx.precise !29
  %1466 = call float @dx.op.unary.f32(i32 23, float %1463), !dx.precise !29
  %1467 = fmul float %1464, 7.884375e+01
  %1468 = fmul float %1465, 7.884375e+01
  %1469 = fmul float %1466, 7.884375e+01
  %1470 = call float @dx.op.unary.f32(i32 21, float %1467), !dx.precise !29
  %1471 = call float @dx.op.unary.f32(i32 21, float %1468), !dx.precise !29
  %1472 = call float @dx.op.unary.f32(i32 21, float %1469), !dx.precise !29
  %1473 = fmul float %1470, 5.000000e-01
  %1474 = call float @dx.op.tertiary.f32(i32 46, float 5.000000e-01, float %1471, float %1473), !dx.precise !29
  %1475 = call float @dx.op.tertiary.f32(i32 46, float 0.000000e+00, float %1472, float %1474), !dx.precise !29
  %1476 = fmul float %1470, 0x3FF9D1B6E0000000
  %1477 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A965080000000, float %1471, float %1476), !dx.precise !29
  %1478 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5AEA60000000, float %1472, float %1477), !dx.precise !29
  %1479 = fmul float %1470, 0x40118322E0000000
  %1480 = call float @dx.op.tertiary.f32(i32 46, float 0xC010FB6EE0000000, float %1471, float %1479), !dx.precise !29
  %1481 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0F68000000000, float %1472, float %1480), !dx.precise !29
  %1482 = fmul float %1422, 0x3FD3600E20000000
  %1483 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE39373E0000000, float %1423, float %1482), !dx.precise !29
  %1484 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB7218700000000, float %1424, float %1483), !dx.precise !29
  %1485 = fmul float %1422, 0x3FC4BF3BC0000000
  %1486 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6D85BC0000000, float %1423, float %1485), !dx.precise !29
  %1487 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBFAB49E0000000, float %1424, float %1486), !dx.precise !29
  %1488 = fmul float %1422, 0x3FA41D4100000000
  %1489 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC1EE7100000000, float %1423, float %1488), !dx.precise !29
  %1490 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9FDD780000000, float %1424, float %1489), !dx.precise !29
  %1491 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1484), !dx.precise !29
  %1492 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1487), !dx.precise !29
  %1493 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1490), !dx.precise !29
  %1494 = fmul float %1491, 0x3F847AE140000000
  %1495 = fmul float %1492, 0x3F847AE140000000
  %1496 = fmul float %1493, 0x3F847AE140000000
  %1497 = call float @dx.op.unary.f32(i32 23, float %1494), !dx.precise !29
  %1498 = call float @dx.op.unary.f32(i32 23, float %1495), !dx.precise !29
  %1499 = call float @dx.op.unary.f32(i32 23, float %1496), !dx.precise !29
  %1500 = fmul float %1497, 0x3FC4640000000000
  %1501 = fmul float %1498, 0x3FC4640000000000
  %1502 = fmul float %1499, 0x3FC4640000000000
  %1503 = call float @dx.op.unary.f32(i32 21, float %1500), !dx.precise !29
  %1504 = call float @dx.op.unary.f32(i32 21, float %1501), !dx.precise !29
  %1505 = call float @dx.op.unary.f32(i32 21, float %1502), !dx.precise !29
  %1506 = fmul float %1503, 0x4032DA0000000000
  %1507 = fmul float %1504, 0x4032DA0000000000
  %1508 = fmul float %1505, 0x4032DA0000000000
  %1509 = fadd float %1506, 8.359375e-01
  %1510 = fadd float %1507, 8.359375e-01
  %1511 = fadd float %1508, 8.359375e-01
  %1512 = fmul float %1503, 1.868750e+01
  %1513 = fmul float %1504, 1.868750e+01
  %1514 = fmul float %1505, 1.868750e+01
  %1515 = fadd float %1512, 1.000000e+00
  %1516 = fadd float %1513, 1.000000e+00
  %1517 = fadd float %1514, 1.000000e+00
  %1518 = fdiv float %1509, %1515
  %1519 = fdiv float %1510, %1516
  %1520 = fdiv float %1511, %1517
  %1521 = call float @dx.op.unary.f32(i32 23, float %1518), !dx.precise !29
  %1522 = call float @dx.op.unary.f32(i32 23, float %1519), !dx.precise !29
  %1523 = call float @dx.op.unary.f32(i32 23, float %1520), !dx.precise !29
  %1524 = fmul float %1521, 7.884375e+01
  %1525 = fmul float %1522, 7.884375e+01
  %1526 = fmul float %1523, 7.884375e+01
  %1527 = call float @dx.op.unary.f32(i32 21, float %1524), !dx.precise !29
  %1528 = call float @dx.op.unary.f32(i32 21, float %1525), !dx.precise !29
  %1529 = call float @dx.op.unary.f32(i32 21, float %1526), !dx.precise !29
  %1530 = fmul float %1527, 0x3FF9D1B6E0000000
  %1531 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A965080000000, float %1528, float %1530), !dx.precise !29
  %1532 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5AEA60000000, float %1529, float %1531), !dx.precise !29
  %1533 = fmul float %1527, 0x40118322E0000000
  %1534 = call float @dx.op.tertiary.f32(i32 46, float 0xC010FB6EE0000000, float %1528, float %1533), !dx.precise !29
  %1535 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0F68000000000, float %1529, float %1534), !dx.precise !29
  %1536 = fmul float %1532, %1532
  %1537 = fmul float %1535, %1535
  %1538 = fadd float %1536, %1537
  %1539 = call float @dx.op.unary.f32(i32 24, float %1538), !dx.precise !29
  %1540 = fmul float %1478, %1478
  %1541 = fmul float %1481, %1481
  %1542 = fadd float %1540, %1541
  %1543 = call float @dx.op.unary.f32(i32 24, float %1542), !dx.precise !29
  %1544 = fdiv float %1543, %1539
  %1545 = fcmp oeq float %1539, 0.000000e+00
  %1546 = select i1 %1545, float 1.000000e+00, float %1544
  %1547 = call float @dx.op.binary.f32(i32 36, float %1546, float 1.000000e+00), !dx.precise !29
  %1548 = call float @dx.op.binary.f32(i32 35, float %1547, float %1414), !dx.precise !29
  %1549 = fmul float %1532, %1548
  %1550 = fmul float %1535, %1548
  %1551 = fdiv float %1415, 0x3FD70A3D80000000
  %1552 = call float @dx.op.unary.f32(i32 7, float %1551), !dx.precise !29
  %1553 = fsub float %1549, %1478
  %1554 = fsub float %1550, %1481
  %1555 = fmul float %1552, %1553
  %1556 = fmul float %1552, %1554
  %1557 = fadd float %1478, %1555
  %1558 = fadd float %1481, %1556
  %1559 = fmul float %1557, %1557
  %1560 = fmul float %1558, %1558
  %1561 = fadd float %1559, %1560
  %1562 = call float @dx.op.unary.f32(i32 24, float %1561), !dx.precise !29
  %1563 = fdiv float %1562, %1543
  %1564 = fcmp oeq float %1543, 0.000000e+00
  %1565 = select i1 %1564, float 1.000000e+00, float %1563
  %1566 = fmul float %1478, %1565
  %1567 = fmul float %1481, %1565
  %1568 = fsub float %1566, %1557
  %1569 = fsub float %1567, %1558
  %1570 = fmul float %1568, 5.000000e-01
  %1571 = fmul float %1569, 5.000000e-01
  %1572 = fadd float %1557, %1570
  %1573 = fadd float %1558, %1571
  %1574 = fmul float %1572, %1572
  %1575 = fmul float %1573, %1573
  %1576 = fadd float %1574, %1575
  %1577 = call float @dx.op.unary.f32(i32 24, float %1576), !dx.precise !29
  %1578 = fdiv float %1577, %1539
  %1579 = select i1 %1545, float 1.000000e+00, float %1578
  %1580 = fmul float %1532, %1579
  %1581 = fmul float %1535, %1579
  %1582 = fsub float %1572, %1580
  %1583 = fsub float %1573, %1581
  %1584 = fmul float %1552, %1582
  %1585 = fmul float %1552, %1583
  %1586 = fadd float %1580, %1584
  %1587 = fadd float %1581, %1585
  %1588 = fsub float %1586, %1572
  %1589 = fsub float %1587, %1573
  %1590 = fmul float %1413, %1588
  %1591 = fmul float %1413, %1589
  %1592 = fadd float %1572, %1590
  %1593 = fadd float %1573, %1591
  %1594 = fmul float %1592, %1592
  %1595 = fmul float %1593, %1593
  %1596 = fadd float %1594, %1595
  %1597 = call float @dx.op.unary.f32(i32 24, float %1596), !dx.precise !29
  %1598 = call float @dx.op.binary.f32(i32 35, float %1597, float 0x3F70624DE0000000), !dx.precise !29
  %1599 = fdiv float %1539, %1598
  %1600 = fmul float %1599, %1592
  %1601 = fmul float %1599, %1593
  %1602 = fsub float %1592, %1600
  %1603 = fsub float %1593, %1601
  %1604 = fmul float %1552, %1602
  %1605 = fmul float %1552, %1603
  %1606 = fadd float %1600, %1604
  %1607 = fadd float %1601, %1605
  %1608 = fsub float %1606, %1580
  %1609 = fsub float %1607, %1581
  %1610 = fmul float %1412, %1608
  %1611 = fmul float %1412, %1609
  %1612 = fadd float %1580, %1610
  %1613 = fadd float %1581, %1611
  %1614 = fmul float %1475, 0x3FEFFFFFE0000000
  %1615 = call float @dx.op.tertiary.f32(i32 46, float 0x3F81A044E0000000, float %1612, float %1614), !dx.precise !29
  %1616 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC6CB180000000, float %1613, float %1615), !dx.precise !29
  %1617 = call float @dx.op.tertiary.f32(i32 46, float 0xBF81A044E0000000, float %1612, float %1614), !dx.precise !29
  %1618 = call float @dx.op.tertiary.f32(i32 46, float 0xBFBC6CB180000000, float %1613, float %1617), !dx.precise !29
  %1619 = fmul float %1475, 0x3FEFFFFF80000000
  %1620 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE1EBE640000000, float %1612, float %1619), !dx.precise !29
  %1621 = call float @dx.op.tertiary.f32(i32 46, float 0xBFD4853BA0000000, float %1613, float %1620), !dx.precise !29
  %1622 = call float @dx.op.unary.f32(i32 23, float %1616), !dx.precise !29
  %1623 = call float @dx.op.unary.f32(i32 23, float %1618), !dx.precise !29
  %1624 = call float @dx.op.unary.f32(i32 23, float %1621), !dx.precise !29
  %1625 = fmul float %1622, 0x3F89F9B580000000
  %1626 = fmul float %1623, 0x3F89F9B580000000
  %1627 = fmul float %1624, 0x3F89F9B580000000
  %1628 = call float @dx.op.unary.f32(i32 21, float %1625), !dx.precise !29
  %1629 = call float @dx.op.unary.f32(i32 21, float %1626), !dx.precise !29
  %1630 = call float @dx.op.unary.f32(i32 21, float %1627), !dx.precise !29
  %1631 = fadd float %1628, -8.359375e-01
  %1632 = fadd float %1629, -8.359375e-01
  %1633 = fadd float %1630, -8.359375e-01
  %1634 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1631), !dx.precise !29
  %1635 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1632), !dx.precise !29
  %1636 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1633), !dx.precise !29
  %1637 = fmul float %1628, 1.868750e+01
  %1638 = fmul float %1629, 1.868750e+01
  %1639 = fmul float %1630, 1.868750e+01
  %1640 = fsub float 0x4032DA0000000000, %1637
  %1641 = fsub float 0x4032DA0000000000, %1638
  %1642 = fsub float 0x4032DA0000000000, %1639
  %1643 = fdiv float %1634, %1640
  %1644 = fdiv float %1635, %1641
  %1645 = fdiv float %1636, %1642
  %1646 = call float @dx.op.unary.f32(i32 23, float %1643), !dx.precise !29
  %1647 = call float @dx.op.unary.f32(i32 23, float %1644), !dx.precise !29
  %1648 = call float @dx.op.unary.f32(i32 23, float %1645), !dx.precise !29
  %1649 = fmul float %1646, 0x40191C0D60000000
  %1650 = fmul float %1647, 0x40191C0D60000000
  %1651 = fmul float %1648, 0x40191C0D60000000
  %1652 = call float @dx.op.unary.f32(i32 21, float %1649), !dx.precise !29
  %1653 = call float @dx.op.unary.f32(i32 21, float %1650), !dx.precise !29
  %1654 = call float @dx.op.unary.f32(i32 21, float %1651), !dx.precise !29
  %1655 = fmul float %1652, 1.000000e+02
  %1656 = fmul float %1653, 1.000000e+02
  %1657 = fmul float %1654, 1.000000e+02
  %1658 = fmul float %1655, 0x40186417E0000000
  %1659 = call float @dx.op.tertiary.f32(i32 46, float 0xC014FEE480000000, float %1656, float %1658), !dx.precise !29
  %1660 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBF00C000000000, float %1657, float %1659), !dx.precise !29
  %1661 = fmul float %1655, 0xBFF5FD8A00000000
  %1662 = call float @dx.op.tertiary.f32(i32 46, float 0x4005040660000000, float %1656, float %1661), !dx.precise !29
  %1663 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCFA47CA0000000, float %1657, float %1662), !dx.precise !29
  %1664 = fmul float %1655, 0xBFADA303C0000000
  %1665 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC97F9100000000, float %1656, float %1664), !dx.precise !29
  %1666 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF4498380000000, float %1657, float %1665), !dx.precise !29
  br label %1667
; <label>:1667
  %1668 = phi float [ %1660, %1410 ], [ %1291, %1403 ]
  %1669 = phi float [ %1663, %1410 ], [ %1294, %1403 ]
  %1670 = phi float [ %1666, %1410 ], [ %1297, %1403 ]
  %1671 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 3)
  %1672 = extractvalue %dx.types.CBufRet.f32 %1671, 1
  %1673 = call float @dx.op.unary.f32(i32 7, float %1672), !dx.precise !29
  %1674 = call float @dx.op.dot3.f32(i32 55, float %1398, float %1399, float %1400, float 0x3FCB37C140000000, float 0x3FE6E2A960000000, float 0x3FB27B3220000000), !dx.precise !29
  %1675 = call float @dx.op.dot3.f32(i32 55, float %1668, float %1669, float %1670, float 0x3FCB37C140000000, float 0x3FE6E2A960000000, float 0x3FB27B3220000000), !dx.precise !29
  %1676 = fcmp olt float %1319, %1674
  br i1 %1676, label %1677, label %1679
; <label>:1677
  %1678 = fdiv float %1319, %1674
  br label %1686
; <label>:1679
  %1680 = fsub float %1319, %1674
  %1681 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1680), !dx.precise !29
  %1682 = fadd float %1675, %1681
  %1683 = fcmp ogt float %1675, 0.000000e+00
  %1684 = fdiv float %1682, %1675
  %1685 = select i1 %1683, float %1684, float 0.000000e+00
  br label %1686
; <label>:1686
  %1687 = phi float [ %1678, %1677 ], [ %1685, %1679 ]
  %1688 = call float @dx.op.unary.f32(i32 7, float %1319), !dx.precise !29
  %1689 = fadd float %1687, -1.000000e+00
  %1690 = fmul float %1688, %1689
  %1691 = fadd float %1690, 1.000000e+00
  %1692 = fsub float %1691, %1687
  %1693 = fmul float %1692, 0.000000e+00
  %1694 = fadd float %1687, %1693
  %1695 = fmul float %1668, %1694
  %1696 = fmul float %1669, %1694
  %1697 = fmul float %1670, %1694
  %1698 = fmul float %1695, 0x3FDA61D620000000
  %1699 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE129A2E0000000, float %1696, float %1698), !dx.precise !29
  %1700 = call float @dx.op.tertiary.f32(i32 46, float 0x3FAA572120000000, float %1697, float %1699), !dx.precise !29
  %1701 = fmul float %1695, 0x3FCB1FA760000000
  %1702 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE5C84A60000000, float %1696, float %1701), !dx.precise !29
  %1703 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBB7E5E00000000, float %1697, float %1702), !dx.precise !29
  %1704 = fmul float %1695, 0x3FB69AFD80000000
  %1705 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD207AE80000000, float %1696, float %1704), !dx.precise !29
  %1706 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE428C920000000, float %1697, float %1705), !dx.precise !29
  %1707 = call float @dx.op.unary.f32(i32 6, float %1700), !dx.precise !29
  %1708 = call float @dx.op.unary.f32(i32 6, float %1703), !dx.precise !29
  %1709 = call float @dx.op.unary.f32(i32 6, float %1706), !dx.precise !29
  %1710 = call float @dx.op.unary.f32(i32 23, float %1707), !dx.precise !29
  %1711 = call float @dx.op.unary.f32(i32 23, float %1708), !dx.precise !29
  %1712 = call float @dx.op.unary.f32(i32 23, float %1709), !dx.precise !29
  %1713 = fmul float %1710, 0x3FD5555560000000
  %1714 = fmul float %1711, 0x3FD5555560000000
  %1715 = fmul float %1712, 0x3FD5555560000000
  %1716 = call float @dx.op.unary.f32(i32 21, float %1713), !dx.precise !29
  %1717 = call float @dx.op.unary.f32(i32 21, float %1714), !dx.precise !29
  %1718 = call float @dx.op.unary.f32(i32 21, float %1715), !dx.precise !29
  %1719 = bitcast float %1700 to i32
  %1720 = bitcast float %1703 to i32
  %1721 = bitcast float %1706 to i32
  %1722 = and i32 %1719, -2147483648
  %1723 = and i32 %1720, -2147483648
  %1724 = and i32 %1721, -2147483648
  %1725 = bitcast float %1716 to i32
  %1726 = bitcast float %1717 to i32
  %1727 = bitcast float %1718 to i32
  %1728 = and i32 %1725, 2147483647
  %1729 = and i32 %1726, 2147483647
  %1730 = and i32 %1727, 2147483647
  %1731 = or i32 %1728, %1722
  %1732 = or i32 %1729, %1723
  %1733 = or i32 %1730, %1724
  %1734 = bitcast i32 %1731 to float
  %1735 = bitcast i32 %1732 to float
  %1736 = bitcast i32 %1733 to float
  %1737 = fmul float %1734, 0x3FCAF02A40000000
  %1738 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9655120000000, float %1735, float %1737), !dx.precise !29
  %1739 = call float @dx.op.tertiary.f32(i32 46, float 0xBF70ADD9C0000000, float %1736, float %1738), !dx.precise !29
  %1740 = fmul float %1734, 0x3FFFA5E1C0000000
  %1741 = call float @dx.op.tertiary.f32(i32 46, float 0xC0036DC1C0000000, float %1735, float %1740), !dx.precise !29
  %1742 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDCD68700000000, float %1736, float %1741), !dx.precise !29
  %1743 = fmul float %1734, 0x3F9A869680000000
  %1744 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE90C7760000000, float %1735, float %1743), !dx.precise !29
  %1745 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE9E0AC00000000, float %1736, float %1744), !dx.precise !29
  %1746 = fmul float %1668, 0x3FDA61D620000000
  %1747 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE129A2E0000000, float %1669, float %1746), !dx.precise !29
  %1748 = call float @dx.op.tertiary.f32(i32 46, float 0x3FAA572120000000, float %1670, float %1747), !dx.precise !29
  %1749 = fmul float %1668, 0x3FCB1FA760000000
  %1750 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE5C84A60000000, float %1669, float %1749), !dx.precise !29
  %1751 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBB7E5E00000000, float %1670, float %1750), !dx.precise !29
  %1752 = fmul float %1668, 0x3FB69AFD80000000
  %1753 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD207AE80000000, float %1669, float %1752), !dx.precise !29
  %1754 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE428C920000000, float %1670, float %1753), !dx.precise !29
  %1755 = call float @dx.op.unary.f32(i32 6, float %1748), !dx.precise !29
  %1756 = call float @dx.op.unary.f32(i32 6, float %1751), !dx.precise !29
  %1757 = call float @dx.op.unary.f32(i32 6, float %1754), !dx.precise !29
  %1758 = call float @dx.op.unary.f32(i32 23, float %1755), !dx.precise !29
  %1759 = call float @dx.op.unary.f32(i32 23, float %1756), !dx.precise !29
  %1760 = call float @dx.op.unary.f32(i32 23, float %1757), !dx.precise !29
  %1761 = fmul float %1758, 0x3FD5555560000000
  %1762 = fmul float %1759, 0x3FD5555560000000
  %1763 = fmul float %1760, 0x3FD5555560000000
  %1764 = call float @dx.op.unary.f32(i32 21, float %1761), !dx.precise !29
  %1765 = call float @dx.op.unary.f32(i32 21, float %1762), !dx.precise !29
  %1766 = call float @dx.op.unary.f32(i32 21, float %1763), !dx.precise !29
  %1767 = bitcast float %1748 to i32
  %1768 = bitcast float %1751 to i32
  %1769 = bitcast float %1754 to i32
  %1770 = and i32 %1767, -2147483648
  %1771 = and i32 %1768, -2147483648
  %1772 = and i32 %1769, -2147483648
  %1773 = bitcast float %1764 to i32
  %1774 = bitcast float %1765 to i32
  %1775 = bitcast float %1766 to i32
  %1776 = and i32 %1773, 2147483647
  %1777 = and i32 %1774, 2147483647
  %1778 = and i32 %1775, 2147483647
  %1779 = or i32 %1776, %1770
  %1780 = or i32 %1777, %1771
  %1781 = or i32 %1778, %1772
  %1782 = bitcast i32 %1779 to float
  %1783 = bitcast i32 %1780 to float
  %1784 = bitcast i32 %1781 to float
  %1785 = fmul float %1782, 0x3FFFA5E1C0000000
  %1786 = call float @dx.op.tertiary.f32(i32 46, float 0xC0036DC1C0000000, float %1783, float %1785), !dx.precise !29
  %1787 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDCD68700000000, float %1784, float %1786), !dx.precise !29
  %1788 = fmul float %1782, 0x3F9A869680000000
  %1789 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE90C7760000000, float %1783, float %1788), !dx.precise !29
  %1790 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE9E0AC00000000, float %1784, float %1789), !dx.precise !29
  %1791 = fmul float %1742, %1742
  %1792 = fmul float %1745, %1745
  %1793 = fadd float %1791, %1792
  %1794 = call float @dx.op.unary.f32(i32 24, float %1793), !dx.precise !29
  %1795 = fsub float %1787, %1742
  %1796 = fsub float %1790, %1745
  %1797 = fadd float %1742, %1795
  %1798 = fadd float %1745, %1796
  %1799 = fmul float %1797, %1797
  %1800 = fmul float %1798, %1798
  %1801 = fadd float %1799, %1800
  %1802 = call float @dx.op.unary.f32(i32 24, float %1801), !dx.precise !29
  %1803 = fdiv float %1794, %1802
  %1804 = fcmp oeq float %1802, 0.000000e+00
  %1805 = select i1 %1804, float 1.000000e+00, float %1803
  %1806 = fmul float %1797, %1805
  %1807 = fmul float %1798, %1805
  %1808 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD95D9920000000, float %1806, float %1739), !dx.precise !29
  %1809 = call float @dx.op.tertiary.f32(i32 46, float 0x3FCB9F7520000000, float %1807, float %1808), !dx.precise !29
  %1810 = call float @dx.op.tertiary.f32(i32 46, float 0xBFBB061180000000, float %1806, float %1739), !dx.precise !29
  %1811 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB058BF40000000, float %1807, float %1810), !dx.precise !29
  %1812 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB6E86F60000000, float %1806, float %1739), !dx.precise !29
  %1813 = call float @dx.op.tertiary.f32(i32 46, float 0xBFF4A9ECC0000000, float %1807, float %1812), !dx.precise !29
  %1814 = fmul float %1809, %1809
  %1815 = fmul float %1811, %1811
  %1816 = fmul float %1813, %1813
  %1817 = fmul float %1809, %1814
  %1818 = fmul float %1811, %1815
  %1819 = fmul float %1813, %1816
  %1820 = fmul float %1817, 0x40104E9560000000
  %1821 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A763180000000, float %1818, float %1820), !dx.precise !29
  %1822 = call float @dx.op.tertiary.f32(i32 46, float 0x3FCD906C40000000, float %1819, float %1821), !dx.precise !29
  %1823 = fmul float %1817, 0xBFF44B85A0000000
  %1824 = call float @dx.op.tertiary.f32(i32 46, float 0x4004E0C880000000, float %1818, float %1823), !dx.precise !29
  %1825 = call float @dx.op.tertiary.f32(i32 46, float 0xBFD5D82D40000000, float %1819, float %1824), !dx.precise !29
  %1826 = fmul float %1817, 0xBF712FEA60000000
  %1827 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE68267C0000000, float %1818, float %1826), !dx.precise !29
  %1828 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5263C0000000, float %1819, float %1827), !dx.precise !29
  %1829 = fmul float %1822, 0x3FE39E7E80000000
  %1830 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD5BABF40000000, float %1825, float %1829), !dx.precise !29
  %1831 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA8421EA0000000, float %1828, float %1830), !dx.precise !29
  %1832 = fmul float %1822, 0x3FB1F83740000000
  %1833 = call float @dx.op.tertiary.f32(i32 46, float 0x3FED52C560000000, float %1825, float %1832), !dx.precise !29
  %1834 = call float @dx.op.tertiary.f32(i32 46, float 0x3F8B8CEE60000000, float %1828, float %1833), !dx.precise !29
  %1835 = fmul float %1822, 0x3F951C4100000000
  %1836 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC0CC3C0000000, float %1825, float %1835), !dx.precise !29
  %1837 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEBD58580000000, float %1828, float %1836), !dx.precise !29
  %1838 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1831), !dx.precise !29
  %1839 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1834), !dx.precise !29
  %1840 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %1837), !dx.precise !29
  %1841 = fmul float %1838, 0x3FFB47E380000000
  %1842 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE3E5B8A0000000, float %1839, float %1841), !dx.precise !29
  %1843 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB5507420000000, float %1840, float %1842), !dx.precise !29
  %1844 = fmul float %1838, 0xBFC0AC3E00000000
  %1845 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF240BC80000000, float %1839, float %1844), !dx.precise !29
  %1846 = call float @dx.op.tertiary.f32(i32 46, float 0xBF859A5B60000000, float %1840, float %1845), !dx.precise !29
  %1847 = fmul float %1838, 0xBF98945600000000
  %1848 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0820E20000000, float %1839, float %1847), !dx.precise !29
  %1849 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2729320000000, float %1840, float %1848), !dx.precise !29
  %1850 = fsub float %1843, %1309
  %1851 = fsub float %1846, %1312
  %1852 = fsub float %1849, %1315
  %1853 = fmul float %1673, %1850
  %1854 = fmul float %1673, %1851
  %1855 = fmul float %1673, %1852
  %1856 = fadd float %1309, %1853
  %1857 = fadd float %1312, %1854
  %1858 = fadd float %1315, %1855
  br label %1869
; <label>:1859
  %1860 = fmul float %695, 0x3FFB47E380000000
  %1861 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE3E5B8A0000000, float %696, float %1860), !dx.precise !29
  %1862 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB5507420000000, float %697, float %1861), !dx.precise !29
  %1863 = fmul float %695, 0xBFC0AC3E00000000
  %1864 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF240BC80000000, float %696, float %1863), !dx.precise !29
  %1865 = call float @dx.op.tertiary.f32(i32 46, float 0xBF859A5B60000000, float %697, float %1864), !dx.precise !29
  %1866 = fmul float %695, 0xBF98945600000000
  %1867 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0820E20000000, float %696, float %1866), !dx.precise !29
  %1868 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2729320000000, float %697, float %1867), !dx.precise !29
  br label %1869
; <label>:1869
  %1870 = phi float [ %1856, %1686 ], [ %1862, %1859 ]
  %1871 = phi float [ %1857, %1686 ], [ %1865, %1859 ]
  %1872 = phi float [ %1858, %1686 ], [ %1868, %1859 ]
  %1873 = call float @dx.op.binary.f32(i32 35, float %1870, float 0.000000e+00), !dx.precise !29
  %1874 = call float @dx.op.binary.f32(i32 35, float %1871, float 0.000000e+00), !dx.precise !29
  %1875 = call float @dx.op.binary.f32(i32 35, float %1872, float 0.000000e+00), !dx.precise !29
  %1876 = icmp eq i32 %27, 6
  %1877 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 4)
  %1878 = extractvalue %dx.types.CBufRet.f32 %1877, 1
  br i1 %1876, label %1879, label %2726
; <label>:1879
  %1880 = fcmp ogt float %1878, 5.000000e-01
  br i1 %1880, label %1881, label %1901
; <label>:1881
  %1882 = fcmp ogt float %1878, 1.500000e+00
  %1883 = call float @dx.op.unary.f32(i32 6, float %80), !dx.precise !29
  %1884 = select i1 %1882, float 0x3FDAAAAAA0000000, float 0x3FDD1745C0000000
  %1885 = call float @dx.op.unary.f32(i32 23, float %1883), !dx.precise !29
  %1886 = fmul float %1884, %1885
  %1887 = call float @dx.op.unary.f32(i32 21, float %1886), !dx.precise !29
  %1888 = call float @dx.op.tertiary.f32(i32 46, float %1887, float 0x3FEE54EDE0000000, float 0x3FAAB12340000000), !dx.precise !29
  %1889 = call float @dx.op.unary.f32(i32 23, float %1888), !dx.precise !29
  %1890 = fmul float %1889, 0x4003333340000000
  %1891 = call float @dx.op.unary.f32(i32 21, float %1890), !dx.precise !29
  %1892 = fdiv float %1887, 0x4029D70A40000000
  %1893 = fcmp ole float %1887, 0x3FA4B5DCC0000000
  %1894 = select i1 %1893, float %1892, float %1891
  %1895 = bitcast float %80 to i32
  %1896 = and i32 %1895, -2147483648
  %1897 = bitcast float %1894 to i32
  %1898 = and i32 %1897, 2147483647
  %1899 = or i32 %1898, %1896
  %1900 = bitcast i32 %1899 to float
  br label %1901
; <label>:1901
  %1902 = phi float [ %1900, %1881 ], [ %80, %1879 ]
  %1903 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %1904 = extractvalue %dx.types.CBufRet.f32 %1903, 0
  %1905 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 1)
  %1906 = extractvalue %dx.types.CBufRet.f32 %1905, 3
  %1907 = extractvalue %dx.types.CBufRet.f32 %1905, 2
  %1908 = extractvalue %dx.types.CBufRet.f32 %1905, 1
  %1909 = extractvalue %dx.types.CBufRet.f32 %1905, 0
  %1910 = fmul float %1873, %1909
  %1911 = fmul float %1874, %1909
  %1912 = fmul float %1875, %1909
  %1913 = fmul float %1910, 0x3FDA649C60000000
  %1914 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD6E2A960000000, float %1911, float %1913), !dx.precise !29
  %1915 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC719FEA0000000, float %1912, float %1914), !dx.precise !29
  %1916 = fmul float %1910, 0x3FCB37C140000000
  %1917 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6E2A960000000, float %1911, float %1916), !dx.precise !29
  %1918 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB27B3220000000, float %1912, float %1917), !dx.precise !29
  %1919 = fmul float %1910, 0x3F93CB7540000000
  %1920 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBE838CA0000000, float %1911, float %1919), !dx.precise !29
  %1921 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEE6AC260000000, float %1912, float %1920), !dx.precise !29
  %1922 = fmul float %1915, 0x3FD1175A20000000
  %1923 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEB1C4120000000, float %1918, float %1922), !dx.precise !29
  %1924 = call float @dx.op.tertiary.f32(i32 46, float 0xBFA1C4BEA0000000, float %1921, float %1923), !dx.precise !29
  %1925 = fmul float %1915, 0xBFD8C5BC60000000
  %1926 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2A599E0000000, float %1918, float %1925), !dx.precise !29
  %1927 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBA5FB4E0000000, float %1921, float %1926), !dx.precise !29
  %1928 = fmul float %1915, 0x3F9B5E87E0000000
  %1929 = call float @dx.op.tertiary.f32(i32 46, float 0xBF9BF24140000000, float %1918, float %1928), !dx.precise !29
  %1930 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE1110340000000, float %1921, float %1929), !dx.precise !29
  %1931 = fmul float %1902, 0x3FDA649C60000000
  %1932 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD6E2A960000000, float %1902, float %1931), !dx.precise !29
  %1933 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC719FEA0000000, float %1902, float %1932), !dx.precise !29
  %1934 = fmul float %1902, 0x3FCB37C140000000
  %1935 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6E2A960000000, float %1902, float %1934), !dx.precise !29
  %1936 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB27B3220000000, float %1902, float %1935), !dx.precise !29
  %1937 = fmul float %1902, 0x3F93CB7540000000
  %1938 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBE838CA0000000, float %1902, float %1937), !dx.precise !29
  %1939 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEE6AC260000000, float %1902, float %1938), !dx.precise !29
  %1940 = fmul float %1933, 0x3FD1175A20000000
  %1941 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEB1C4120000000, float %1936, float %1940), !dx.precise !29
  %1942 = call float @dx.op.tertiary.f32(i32 46, float 0xBFA1C4BEA0000000, float %1939, float %1941), !dx.precise !29
  %1943 = fmul float %1933, 0xBFD8C5BC60000000
  %1944 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2A599E0000000, float %1936, float %1943), !dx.precise !29
  %1945 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBA5FB4E0000000, float %1939, float %1944), !dx.precise !29
  %1946 = fmul float %1933, 0x3F9B5E87E0000000
  %1947 = call float @dx.op.tertiary.f32(i32 46, float 0xBF9BF24140000000, float %1936, float %1946), !dx.precise !29
  %1948 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE1110340000000, float %1939, float %1947), !dx.precise !29
  %1949 = call float @dx.op.binary.f32(i32 35, float %1906, float 0x3EB0C6F7A0000000), !dx.precise !29
  %1950 = call float @dx.op.unary.f32(i32 6, float %1924), !dx.precise !29
  %1951 = call float @dx.op.unary.f32(i32 6, float %1927), !dx.precise !29
  %1952 = call float @dx.op.unary.f32(i32 6, float %1930), !dx.precise !29
  %1953 = fcmp une float %1908, 1.000000e+00
  br i1 %1953, label %1954, label %2016
; <label>:1954
  %1955 = fdiv float %1950, 0x3FC87F2600000000
  %1956 = fdiv float %1951, 0x3FC4F5D740000000
  %1957 = fdiv float %1952, 0x3FBAAD67E0000000
  %1958 = call float @dx.op.unary.f32(i32 6, float %1955), !dx.precise !29
  %1959 = call float @dx.op.unary.f32(i32 6, float %1956), !dx.precise !29
  %1960 = call float @dx.op.unary.f32(i32 6, float %1957), !dx.precise !29
  %1961 = fcmp ogt float %1908, 1.000000e+00
  %1962 = call float @dx.op.unary.f32(i32 23, float %1958), !dx.precise !29
  %1963 = call float @dx.op.unary.f32(i32 23, float %1959), !dx.precise !29
  %1964 = call float @dx.op.unary.f32(i32 23, float %1960), !dx.precise !29
  br i1 %1961, label %1965, label %1987
; <label>:1965
  %1966 = fmul float %1908, %1962
  %1967 = fmul float %1908, %1963
  %1968 = fmul float %1908, %1964
  %1969 = call float @dx.op.unary.f32(i32 21, float %1966), !dx.precise !29
  %1970 = call float @dx.op.unary.f32(i32 21, float %1967), !dx.precise !29
  %1971 = call float @dx.op.unary.f32(i32 21, float %1968), !dx.precise !29
  %1972 = fmul float %1969, 0x3FC87F2600000000
  %1973 = fmul float %1970, 0x3FC4F5D740000000
  %1974 = fmul float %1971, 0x3FBAAD67E0000000
  %1975 = fsub float %1972, %1950
  %1976 = fsub float %1973, %1951
  %1977 = fsub float %1974, %1952
  %1978 = fmul float %1950, %1975
  %1979 = fmul float %1951, %1976
  %1980 = fmul float %1952, %1977
  %1981 = fadd float %1950, %1978
  %1982 = fadd float %1951, %1979
  %1983 = fadd float %1952, %1980
  %1984 = call float @dx.op.binary.f32(i32 35, float %1950, float %1981), !dx.precise !29
  %1985 = call float @dx.op.binary.f32(i32 35, float %1951, float %1982), !dx.precise !29
  %1986 = call float @dx.op.binary.f32(i32 35, float %1952, float %1983), !dx.precise !29
  br label %2016
; <label>:1987
  %1988 = fsub float 2.000000e+00, %1908
  %1989 = fmul float %1988, %1962
  %1990 = fmul float %1988, %1963
  %1991 = fmul float %1988, %1964
  %1992 = call float @dx.op.unary.f32(i32 21, float %1989), !dx.precise !29
  %1993 = call float @dx.op.unary.f32(i32 21, float %1990), !dx.precise !29
  %1994 = call float @dx.op.unary.f32(i32 21, float %1991), !dx.precise !29
  %1995 = fmul float %1992, 0x3FC87F2600000000
  %1996 = fmul float %1993, 0x3FC4F5D740000000
  %1997 = fmul float %1994, 0x3FBAAD67E0000000
  %1998 = fadd float %1995, 1.000000e+00
  %1999 = fadd float %1996, 1.000000e+00
  %2000 = fadd float %1997, 1.000000e+00
  %2001 = fsub float %1998, %1950
  %2002 = fsub float %1999, %1951
  %2003 = fsub float %2000, %1952
  %2004 = fdiv float %1950, %2001
  %2005 = fcmp oeq float %2001, 0.000000e+00
  %2006 = select i1 %2005, float %1950, float %2004
  %2007 = fdiv float %1951, %2002
  %2008 = fcmp oeq float %2002, 0.000000e+00
  %2009 = select i1 %2008, float %1951, float %2007
  %2010 = fdiv float %1952, %2003
  %2011 = fcmp oeq float %2003, 0.000000e+00
  %2012 = select i1 %2011, float %1952, float %2010
  %2013 = call float @dx.op.binary.f32(i32 36, float %1950, float %2006), !dx.precise !29
  %2014 = call float @dx.op.binary.f32(i32 36, float %1951, float %2009), !dx.precise !29
  %2015 = call float @dx.op.binary.f32(i32 36, float %1952, float %2012), !dx.precise !29
  br label %2016
; <label>:2016
  %2017 = phi float [ %1984, %1965 ], [ %2013, %1987 ], [ %1950, %1901 ]
  %2018 = phi float [ %1985, %1965 ], [ %2014, %1987 ], [ %1951, %1901 ]
  %2019 = phi float [ %1986, %1965 ], [ %2015, %1987 ], [ %1952, %1901 ]
  %2020 = fcmp une float %1907, 1.000000e+00
  br i1 %2020, label %2021, label %2089
; <label>:2021
  %2022 = fdiv float %2017, 0x3FC87F2600000000
  %2023 = fdiv float %2018, 0x3FC4F5D740000000
  %2024 = fdiv float %2019, 0x3FBAAD67E0000000
  %2025 = call float @dx.op.unary.f32(i32 6, float %2022), !dx.precise !29
  %2026 = call float @dx.op.unary.f32(i32 6, float %2023), !dx.precise !29
  %2027 = call float @dx.op.unary.f32(i32 6, float %2024), !dx.precise !29
  %2028 = fcmp ogt float %1907, 1.000000e+00
  %2029 = call float @dx.op.unary.f32(i32 23, float %2025), !dx.precise !29
  %2030 = call float @dx.op.unary.f32(i32 23, float %2026), !dx.precise !29
  %2031 = call float @dx.op.unary.f32(i32 23, float %2027), !dx.precise !29
  %2032 = fmul float %2017, 0x3FC87F2600000000
  %2033 = fmul float %2018, 0x3FC4F5D740000000
  %2034 = fmul float %2019, 0x3FBAAD67E0000000
  br i1 %2028, label %2035, label %2060
; <label>:2035
  %2036 = fmul float %1907, %2029
  %2037 = fmul float %1907, %2030
  %2038 = fmul float %1907, %2031
  %2039 = call float @dx.op.unary.f32(i32 21, float %2036), !dx.precise !29
  %2040 = call float @dx.op.unary.f32(i32 21, float %2037), !dx.precise !29
  %2041 = call float @dx.op.unary.f32(i32 21, float %2038), !dx.precise !29
  %2042 = fdiv float %2032, %2039
  %2043 = fcmp oeq float %2039, 0.000000e+00
  %2044 = fdiv float %2033, %2040
  %2045 = fcmp oeq float %2040, 0.000000e+00
  %2046 = fdiv float %2034, %2041
  %2047 = fcmp oeq float %2041, 0.000000e+00
  %2048 = fadd float %2042, 1.000000e+00
  %2049 = select i1 %2043, float 1.000000e+00, float %2048
  %2050 = fadd float %2044, 1.000000e+00
  %2051 = select i1 %2045, float 1.000000e+00, float %2050
  %2052 = fadd float %2046, 1.000000e+00
  %2053 = select i1 %2047, float 1.000000e+00, float %2052
  %2054 = fmul float %2017, %2049
  %2055 = fmul float %2018, %2051
  %2056 = fmul float %2019, %2053
  %2057 = call float @dx.op.binary.f32(i32 35, float %2017, float %2054), !dx.precise !29
  %2058 = call float @dx.op.binary.f32(i32 35, float %2018, float %2055), !dx.precise !29
  %2059 = call float @dx.op.binary.f32(i32 35, float %2019, float %2056), !dx.precise !29
  br label %2089
; <label>:2060
  %2061 = fsub float 2.000000e+00, %1907
  %2062 = fmul float %2061, %2029
  %2063 = fmul float %2061, %2030
  %2064 = fmul float %2061, %2031
  %2065 = call float @dx.op.unary.f32(i32 21, float %2062), !dx.precise !29
  %2066 = call float @dx.op.unary.f32(i32 21, float %2063), !dx.precise !29
  %2067 = call float @dx.op.unary.f32(i32 21, float %2064), !dx.precise !29
  %2068 = fdiv float %2032, %2065
  %2069 = fcmp oeq float %2065, 0.000000e+00
  %2070 = fdiv float %2033, %2066
  %2071 = fcmp oeq float %2066, 0.000000e+00
  %2072 = fdiv float %2034, %2067
  %2073 = fcmp oeq float %2067, 0.000000e+00
  %2074 = fsub float 1.000000e+00, %2068
  %2075 = select i1 %2069, float 1.000000e+00, float %2074
  %2076 = fsub float 1.000000e+00, %2070
  %2077 = select i1 %2071, float 1.000000e+00, float %2076
  %2078 = fsub float 1.000000e+00, %2072
  %2079 = select i1 %2073, float 1.000000e+00, float %2078
  %2080 = fmul float %2017, %2075
  %2081 = fmul float %2018, %2077
  %2082 = fmul float %2019, %2079
  %2083 = call float @dx.op.binary.f32(i32 35, float %2080, float 0.000000e+00), !dx.precise !29
  %2084 = call float @dx.op.binary.f32(i32 35, float %2081, float 0.000000e+00), !dx.precise !29
  %2085 = call float @dx.op.binary.f32(i32 35, float %2082, float 0.000000e+00), !dx.precise !29
  %2086 = call float @dx.op.binary.f32(i32 36, float %2083, float %2017), !dx.precise !29
  %2087 = call float @dx.op.binary.f32(i32 36, float %2084, float %2018), !dx.precise !29
  %2088 = call float @dx.op.binary.f32(i32 36, float %2085, float %2019), !dx.precise !29
  br label %2089
; <label>:2089
  %2090 = phi float [ %2057, %2035 ], [ %2086, %2060 ], [ %2017, %2016 ]
  %2091 = phi float [ %2058, %2035 ], [ %2087, %2060 ], [ %2018, %2016 ]
  %2092 = phi float [ %2059, %2035 ], [ %2088, %2060 ], [ %2019, %2016 ]
  %2093 = call float @dx.op.binary.f32(i32 35, float %1904, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2094 = fdiv float %2093, %1949
  %2095 = fcmp oeq float %1949, 0.000000e+00
  %2096 = select i1 %2095, float 1.000000e+00, float %2094
  %2097 = fadd float %2096, -1.000000e+00
  %2098 = call float @dx.op.unary.f32(i32 6, float %2097), !dx.precise !29
  %2099 = fcmp ugt float %2098, 0x3EE4F8B580000000
  br i1 %2099, label %2100, label %2130
; <label>:2100
  %2101 = fmul float %2090, 0x3FE613AEE0000000
  %2102 = fmul float %2091, 0x3FD64AE7E0000000
  %2103 = fmul float %2092, 0x3FA30698E0000000
  %2104 = fdiv float %2101, 0x3FC87F2600000000
  %2105 = fdiv float %2102, 0x3FC4F5D740000000
  %2106 = fdiv float %2103, 0x3FBAAD67E0000000
  %2107 = fadd float %2104, %2105
  %2108 = call float @dx.op.binary.f32(i32 35, float %2107, float 0.000000e+00), !dx.precise !29
  %2109 = fdiv float 1.000000e+00, %2108
  %2110 = fcmp oeq float %2108, 0.000000e+00
  %2111 = select i1 %2110, float 0.000000e+00, float %2109
  %2112 = fmul float %2104, %2111
  %2113 = fmul float %2106, %2111
  %2114 = fadd float %2112, 0xBFE5439A80000000
  %2115 = fadd float %2113, 0xBFA2534680000000
  %2116 = fmul float %2096, %2114
  %2117 = fmul float %2096, %2115
  %2118 = fadd float %2116, 0x3FE5439A80000000
  %2119 = fadd float %2117, 0x3FA2534680000000
  %2120 = fsub float 1.000000e+00, %2118
  %2121 = fmul float %2108, %2118
  %2122 = fmul float %2108, %2120
  %2123 = fmul float %2108, %2119
  %2124 = fmul float %2121, 0x3FC87F2600000000
  %2125 = fmul float %2122, 0x3FC4F5D740000000
  %2126 = fmul float %2123, 0x3FBAAD67E0000000
  %2127 = fdiv float %2124, 0x3FE613AEE0000000
  %2128 = fdiv float %2125, 0x3FD64AE7E0000000
  %2129 = fdiv float %2126, 0x3FA30698E0000000
  br label %2130
; <label>:2130
  %2131 = phi float [ %2127, %2100 ], [ %2090, %2089 ]
  %2132 = phi float [ %2128, %2100 ], [ %2091, %2089 ]
  %2133 = phi float [ %2129, %2100 ], [ %2092, %2089 ]
  %2134 = bitcast float %1924 to i32
  %2135 = bitcast float %1927 to i32
  %2136 = bitcast float %1930 to i32
  %2137 = and i32 %2134, -2147483648
  %2138 = and i32 %2135, -2147483648
  %2139 = and i32 %2136, -2147483648
  %2140 = bitcast float %2131 to i32
  %2141 = bitcast float %2132 to i32
  %2142 = bitcast float %2133 to i32
  %2143 = and i32 %2140, 2147483647
  %2144 = and i32 %2141, 2147483647
  %2145 = and i32 %2142, 2147483647
  %2146 = or i32 %2143, %2137
  %2147 = or i32 %2144, %2138
  %2148 = or i32 %2145, %2139
  %2149 = bitcast i32 %2146 to float
  %2150 = bitcast i32 %2147 to float
  %2151 = bitcast i32 %2148 to float
  %2152 = fmul float %1942, 0x3FE613AEE0000000
  %2153 = fmul float %1945, 0x3FD64AE7E0000000
  %2154 = fadd float %2152, %2153
  %2155 = call float @dx.op.binary.f32(i32 35, float %2154, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2156 = call float @dx.op.binary.f32(i32 35, float %2155, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2157 = fdiv float %2156, 0x3FC83385C0000000
  %2158 = call float @dx.op.binary.f32(i32 35, float %2157, float 0x3FF0000100000000), !dx.precise !29
  %2159 = call float @dx.op.unary.f32(i32 23, float %2158), !dx.precise !29
  %2160 = fmul float %2159, 0x3FD3441360000000
  %2161 = call float @dx.op.binary.f32(i32 35, float %2160, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2162 = fdiv float 0x3FFD9999A0000000, %2161
  %2163 = call float @dx.op.binary.f32(i32 35, float %2162, float 1.000000e+00), !dx.precise !29
  %2164 = call float @dx.op.binary.f32(i32 35, float %2163, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2165 = fdiv float 1.000000e+00, %2164
  %2166 = call float @dx.op.binary.f32(i32 35, float %1942, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2167 = call float @dx.op.binary.f32(i32 35, float %1945, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2168 = call float @dx.op.binary.f32(i32 35, float %1948, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2169 = fdiv float 0x3FC87F2600000000, %2166
  %2170 = fdiv float 0x3FC4F5D740000000, %2167
  %2171 = fdiv float 0x3FBAAD67E0000000, %2168
  %2172 = call float @dx.op.binary.f32(i32 35, float %2169, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2173 = call float @dx.op.binary.f32(i32 35, float %2170, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2174 = call float @dx.op.binary.f32(i32 35, float %2171, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2175 = call float @dx.op.unary.f32(i32 23, float %2172), !dx.precise !29
  %2176 = call float @dx.op.unary.f32(i32 23, float %2173), !dx.precise !29
  %2177 = call float @dx.op.unary.f32(i32 23, float %2174), !dx.precise !29
  %2178 = fmul float %2164, %2175
  %2179 = fmul float %2164, %2176
  %2180 = fmul float %2164, %2177
  %2181 = call float @dx.op.unary.f32(i32 21, float %2178), !dx.precise !29
  %2182 = call float @dx.op.unary.f32(i32 21, float %2179), !dx.precise !29
  %2183 = call float @dx.op.unary.f32(i32 21, float %2180), !dx.precise !29
  %2184 = fsub float 1.000000e+00, %2181
  %2185 = fsub float 1.000000e+00, %2182
  %2186 = fsub float 1.000000e+00, %2183
  %2187 = call float @dx.op.binary.f32(i32 35, float %2184, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2188 = call float @dx.op.binary.f32(i32 35, float %2185, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2189 = call float @dx.op.binary.f32(i32 35, float %2186, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2190 = fdiv float %1949, %2187
  %2191 = fdiv float %1949, %2188
  %2192 = fdiv float %1949, %2189
  %2193 = fmul float %2164, %2190
  %2194 = fmul float %2164, %2191
  %2195 = fmul float %2164, %2192
  %2196 = fdiv float %2131, 0x3FC87F2600000000
  %2197 = fdiv float %2132, 0x3FC4F5D740000000
  %2198 = fdiv float %2133, 0x3FBAAD67E0000000
  %2199 = call float @dx.op.binary.f32(i32 35, float %2196, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2200 = call float @dx.op.binary.f32(i32 35, float %2197, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2201 = call float @dx.op.binary.f32(i32 35, float %2198, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2202 = call float @dx.op.unary.f32(i32 23, float %2199), !dx.precise !29
  %2203 = call float @dx.op.unary.f32(i32 23, float %2200), !dx.precise !29
  %2204 = call float @dx.op.unary.f32(i32 23, float %2201), !dx.precise !29
  %2205 = fmul float %2193, %2202
  %2206 = fmul float %2194, %2203
  %2207 = fmul float %2195, %2204
  %2208 = call float @dx.op.unary.f32(i32 21, float %2205), !dx.precise !29
  %2209 = call float @dx.op.unary.f32(i32 21, float %2206), !dx.precise !29
  %2210 = call float @dx.op.unary.f32(i32 21, float %2207), !dx.precise !29
  %2211 = fdiv float %1942, 0x3FC87F2600000000
  %2212 = fdiv float %1945, 0x3FC4F5D740000000
  %2213 = fdiv float %1948, 0x3FBAAD67E0000000
  %2214 = call float @dx.op.binary.f32(i32 35, float %2211, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2215 = call float @dx.op.binary.f32(i32 35, float %2212, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2216 = call float @dx.op.binary.f32(i32 35, float %2213, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2217 = call float @dx.op.unary.f32(i32 23, float %2214), !dx.precise !29
  %2218 = call float @dx.op.unary.f32(i32 23, float %2215), !dx.precise !29
  %2219 = call float @dx.op.unary.f32(i32 23, float %2216), !dx.precise !29
  %2220 = fmul float %2164, %2217
  %2221 = fmul float %2164, %2218
  %2222 = fmul float %2164, %2219
  %2223 = call float @dx.op.unary.f32(i32 21, float %2220), !dx.precise !29
  %2224 = call float @dx.op.unary.f32(i32 21, float %2221), !dx.precise !29
  %2225 = call float @dx.op.unary.f32(i32 21, float %2222), !dx.precise !29
  %2226 = fadd float %2223, -1.000000e+00
  %2227 = fadd float %2224, -1.000000e+00
  %2228 = fadd float %2225, -1.000000e+00
  %2229 = fadd float %2208, %2226
  %2230 = fadd float %2209, %2227
  %2231 = fadd float %2210, %2228
  %2232 = call float @dx.op.binary.f32(i32 35, float %2229, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2233 = call float @dx.op.binary.f32(i32 35, float %2230, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2234 = call float @dx.op.binary.f32(i32 35, float %2231, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2235 = fdiv float %2208, %2232
  %2236 = fdiv float %2209, %2233
  %2237 = fdiv float %2210, %2234
  %2238 = call float @dx.op.unary.f32(i32 23, float %2235), !dx.precise !29
  %2239 = call float @dx.op.unary.f32(i32 23, float %2236), !dx.precise !29
  %2240 = call float @dx.op.unary.f32(i32 23, float %2237), !dx.precise !29
  %2241 = fmul float %2165, %2238
  %2242 = fmul float %2165, %2239
  %2243 = fmul float %2165, %2240
  %2244 = call float @dx.op.unary.f32(i32 21, float %2241), !dx.precise !29
  %2245 = call float @dx.op.unary.f32(i32 21, float %2242), !dx.precise !29
  %2246 = call float @dx.op.unary.f32(i32 21, float %2243), !dx.precise !29
  %2247 = fmul float %1942, %2244
  %2248 = fmul float %1945, %2245
  %2249 = fmul float %1948, %2246
  %2250 = bitcast float %2247 to i32
  %2251 = bitcast float %2248 to i32
  %2252 = bitcast float %2249 to i32
  %2253 = and i32 %2250, 2147483647
  %2254 = and i32 %2251, 2147483647
  %2255 = and i32 %2252, 2147483647
  %2256 = or i32 %2253, %2137
  %2257 = or i32 %2254, %2138
  %2258 = or i32 %2255, %2139
  %2259 = bitcast i32 %2256 to float
  %2260 = bitcast i32 %2257 to float
  %2261 = bitcast i32 %2258 to float
  %2262 = fmul float %2259, 0x3FE613AEE0000000
  %2263 = fmul float %2260, 0x3FD64AE7E0000000
  %2264 = fmul float %2261, 0x3FA30698E0000000
  %2265 = fdiv float %2262, 0x3FC87F2600000000
  %2266 = fdiv float %2263, 0x3FC4F5D740000000
  %2267 = fdiv float %2264, 0x3FBAAD67E0000000
  %2268 = fmul float %2149, 0x3FE613AEE0000000
  %2269 = fmul float %2150, 0x3FD64AE7E0000000
  %2270 = fmul float %2151, 0x3FA30698E0000000
  %2271 = fdiv float %2268, 0x3FC87F2600000000
  %2272 = fdiv float %2269, 0x3FC4F5D740000000
  %2273 = fdiv float %2270, 0x3FBAAD67E0000000
  %2274 = fadd float %2271, %2272
  %2275 = call float @dx.op.binary.f32(i32 35, float %2274, float 0.000000e+00), !dx.precise !29
  %2276 = fdiv float 1.000000e+00, %2275
  %2277 = fcmp oeq float %2275, 0.000000e+00
  %2278 = select i1 %2277, float 0.000000e+00, float %2276
  %2279 = fmul float %2271, %2278
  %2280 = fmul float %2273, %2278
  %2281 = fadd float %2279, 0xBFE5439A80000000
  %2282 = fadd float %2280, 0xBFA2534680000000
  %2283 = fadd float %2265, %2266
  %2284 = call float @dx.op.binary.f32(i32 35, float %2283, float 0.000000e+00), !dx.precise !29
  %2285 = fdiv float 1.000000e+00, %2284
  %2286 = fcmp oeq float %2284, 0.000000e+00
  %2287 = select i1 %2286, float 0.000000e+00, float %2285
  %2288 = fmul float %2265, %2287
  %2289 = fmul float %2267, %2287
  %2290 = fadd float %2288, 0xBFE5439A80000000
  %2291 = fadd float %2289, 0xBFA2534680000000
  %2292 = call float @dx.op.dot2.f32(i32 54, float %2290, float %2291, float %2290, float %2291), !dx.precise !29
  %2293 = call float @dx.op.binary.f32(i32 35, float %2292, float 0x3E7AD7F2A0000000), !dx.precise !29
  %2294 = call float @dx.op.unary.f32(i32 25, float %2293), !dx.precise !29
  %2295 = fmul float %2292, %2294
  %2296 = call float @dx.op.dot2.f32(i32 54, float %2281, float %2282, float %2281, float %2282), !dx.precise !29
  %2297 = call float @dx.op.binary.f32(i32 35, float %2296, float 0x3E7AD7F2A0000000), !dx.precise !29
  %2298 = call float @dx.op.unary.f32(i32 25, float %2297), !dx.precise !29
  %2299 = fmul float %2295, %2298
  %2300 = fmul float %2281, %2299
  %2301 = fmul float %2282, %2299
  %2302 = fsub float %2300, %2290
  %2303 = fsub float %2301, %2291
  %2304 = fmul float %2302, 5.000000e-01
  %2305 = fmul float %2303, 5.000000e-01
  %2306 = fadd float %2290, %2304
  %2307 = fadd float %2291, %2305
  %2308 = call float @dx.op.dot2.f32(i32 54, float %2306, float %2307, float %2306, float %2307), !dx.precise !29
  %2309 = call float @dx.op.binary.f32(i32 35, float %2308, float 0x3E7AD7F2A0000000), !dx.precise !29
  %2310 = call float @dx.op.unary.f32(i32 25, float %2309), !dx.precise !29
  %2311 = fmul float %2295, %2310
  %2312 = fmul float %2311, %2306
  %2313 = fmul float %2311, %2307
  %2314 = fadd float %2312, 0x3FE5439A80000000
  %2315 = fadd float %2313, 0x3FA2534680000000
  %2316 = fsub float 1.000000e+00, %2314
  %2317 = fmul float %2284, %2314
  %2318 = fmul float %2284, %2316
  %2319 = fmul float %2284, %2315
  %2320 = fadd float %2271, 0xBFE613AEE0000000
  %2321 = fadd float %2272, 0xBFD64AE7E0000000
  %2322 = fadd float %2273, 0xBFA30698E0000000
  %2323 = fmul float %2321, 0x3FFFB0BB00000000
  %2324 = fsub float %2320, %2323
  %2325 = fsub float -0.000000e+00, %2320
  %2326 = fsub float %2325, %2321
  %2327 = fmul float %2322, 0x403BF084C0000000
  %2328 = fadd float %2326, %2327
  %2329 = fdiv float %2324, 0x3FF09C9160000000
  %2330 = fdiv float %2328, 0x3FF09C9160000000
  %2331 = call float @dx.op.unary.f32(i32 6, float %2149), !dx.precise !29
  %2332 = call float @dx.op.unary.f32(i32 6, float %2150), !dx.precise !29
  %2333 = call float @dx.op.unary.f32(i32 6, float %2151), !dx.precise !29
  %2334 = fdiv float %2331, 0x3FC87F2600000000
  %2335 = fdiv float %2332, 0x3FC4F5D740000000
  %2336 = fdiv float %2333, 0x3FBAAD67E0000000
  %2337 = fsub float %2334, %2335
  %2338 = call float @dx.op.binary.f32(i32 35, float %2337, float 0.000000e+00), !dx.precise !29
  %2339 = fsub float %2336, %2335
  %2340 = call float @dx.op.binary.f32(i32 35, float %2339, float 0.000000e+00), !dx.precise !29
  %2341 = fadd float %2338, %2340
  %2342 = call float @dx.op.binary.f32(i32 35, float %2341, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2343 = call float @dx.op.binary.f32(i32 36, float %2338, float %2340), !dx.precise !29
  %2344 = fdiv float %2343, %2342
  %2345 = fcmp oeq float %2342, 0.000000e+00
  %2346 = fadd float %2344, 0xBF947AE140000000
  %2347 = fdiv float %2346, 0x3FC0A3D720000000
  %2348 = select i1 %2345, float 0xBFC3B13B00000000, float %2347
  %2349 = call float @dx.op.unary.f32(i32 7, float %2348), !dx.precise !29
  %2350 = fmul float %2349, 2.000000e+00
  %2351 = fsub float 3.000000e+00, %2350
  %2352 = fmul float %2349, %2351
  %2353 = fmul float %2349, %2352
  %2354 = fmul float %2329, %2329
  %2355 = fmul float %2330, %2330
  %2356 = fadd float %2354, %2355
  %2357 = call float @dx.op.unary.f32(i32 24, float %2356), !dx.precise !29
  %2358 = call float @dx.op.binary.f32(i32 35, float %2357, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2359 = fdiv float %2329, %2358
  %2360 = call float @dx.op.unary.f32(i32 7, float %2359), !dx.precise !29
  %2361 = fdiv float %2330, %2358
  %2362 = call float @dx.op.unary.f32(i32 7, float %2361), !dx.precise !29
  %2363 = call float @dx.op.unary.f32(i32 6, float %2330), !dx.precise !29
  %2364 = call float @dx.op.unary.f32(i32 6, float %2329), !dx.precise !29
  %2365 = call float @dx.op.binary.f32(i32 36, float %2364, float %2363), !dx.precise !29
  %2366 = call float @dx.op.binary.f32(i32 35, float %2364, float %2363), !dx.precise !29
  %2367 = call float @dx.op.binary.f32(i32 35, float %2366, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2368 = fdiv float %2365, %2367
  %2369 = call float @dx.op.unary.f32(i32 7, float %2368), !dx.precise !29
  %2370 = fmul float %2360, 2.000000e+00
  %2371 = fmul float %2370, %2362
  %2372 = fmul float %2371, %2369
  %2373 = call float @dx.op.unary.f32(i32 7, float %2372), !dx.precise !29
  %2374 = call float @dx.op.binary.f32(i32 35, float %2353, float %2373), !dx.precise !29
  %2375 = fsub float 1.000000e+00, %2374
  %2376 = fadd float %2334, %2335
  %2377 = call float @dx.op.binary.f32(i32 35, float %2376, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2378 = fdiv float %2335, %2377
  %2379 = fcmp oeq float %2377, 0.000000e+00
  %2380 = call float @dx.op.binary.f32(i32 35, float %2334, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2381 = fdiv float %2338, %2380
  %2382 = call float @dx.op.unary.f32(i32 7, float %2381), !dx.precise !29
  %2383 = fmul float %2378, 4.000000e+00
  %2384 = select i1 %2379, float 0.000000e+00, float %2383
  %2385 = call float @dx.op.unary.f32(i32 7, float %2384), !dx.precise !29
  %2386 = fmul float %2382, %2385
  %2387 = call float @dx.op.binary.f32(i32 35, float %2336, float 0x3EB0C6F7A0000000), !dx.precise !29
  %2388 = fdiv float %2340, %2387
  %2389 = call float @dx.op.unary.f32(i32 7, float %2388), !dx.precise !29
  %2390 = fmul float %2389, 0x3FC3333340000000
  %2391 = fmul float %2386, 0x3FBEB851E0000000
  %2392 = fmul float %2390, 0x3F999999A0000000
  %2393 = fadd float %2391, %2392
  %2394 = fmul float %2375, %2393
  %2395 = fadd float %2317, %2318
  %2396 = call float @dx.op.binary.f32(i32 35, float %2395, float 0.000000e+00), !dx.precise !29
  %2397 = fdiv float 1.000000e+00, %2396
  %2398 = fcmp oeq float %2396, 0.000000e+00
  %2399 = select i1 %2398, float 0.000000e+00, float %2397
  %2400 = fmul float %2317, %2399
  %2401 = fmul float %2319, %2399
  %2402 = fadd float %2400, 0xBFE5439A80000000
  %2403 = fadd float %2401, 0xBFA2534680000000
  %2404 = call float @dx.op.dot2.f32(i32 54, float %2402, float %2403, float %2402, float %2403), !dx.precise !29
  %2405 = call float @dx.op.binary.f32(i32 35, float %2404, float 0x3E7AD7F2A0000000), !dx.precise !29
  %2406 = call float @dx.op.unary.f32(i32 25, float %2405), !dx.precise !29
  %2407 = fmul float %2404, %2406
  %2408 = call float @dx.op.unary.f32(i32 7, float %2394), !dx.precise !29
  %2409 = fmul float %2407, 0x3FF80B16C0000000
  %2410 = fmul float %2409, 0xBFE5439A80000000
  %2411 = fmul float %2409, 0xBFA2534680000000
  %2412 = fsub float %2410, %2402
  %2413 = fsub float %2411, %2403
  %2414 = fmul float %2408, %2412
  %2415 = fmul float %2408, %2413
  %2416 = fadd float %2402, %2414
  %2417 = fadd float %2403, %2415
  %2418 = call float @dx.op.dot2.f32(i32 54, float %2416, float %2417, float %2416, float %2417), !dx.precise !29
  %2419 = call float @dx.op.binary.f32(i32 35, float %2418, float 0x3E7AD7F2A0000000), !dx.precise !29
  %2420 = call float @dx.op.unary.f32(i32 25, float %2419), !dx.precise !29
  %2421 = fmul float %2407, %2420
  %2422 = fmul float %2421, %2416
  %2423 = fmul float %2421, %2417
  %2424 = fadd float %2422, 0x3FE5439A80000000
  %2425 = fadd float %2423, 0x3FA2534680000000
  %2426 = fsub float 1.000000e+00, %2424
  %2427 = fmul float %2396, %2424
  %2428 = fmul float %2396, %2426
  %2429 = fmul float %2396, %2425
  %2430 = call float @dx.op.binary.f32(i32 35, float %2427, float 0.000000e+00), !dx.precise !29
  %2431 = call float @dx.op.binary.f32(i32 35, float %2428, float 0.000000e+00), !dx.precise !29
  %2432 = call float @dx.op.binary.f32(i32 35, float %2429, float 0.000000e+00), !dx.precise !29
  %2433 = call float @dx.op.binary.f32(i32 35, float %2430, float 0.000000e+00), !dx.precise !29
  %2434 = call float @dx.op.binary.f32(i32 35, float %2431, float 0.000000e+00), !dx.precise !29
  %2435 = call float @dx.op.binary.f32(i32 35, float %2432, float 0.000000e+00), !dx.precise !29
  %2436 = fadd float %2433, %2434
  %2437 = call float @dx.op.binary.f32(i32 35, float %2436, float 0.000000e+00), !dx.precise !29
  %2438 = fdiv float 1.000000e+00, %2437
  %2439 = fcmp oeq float %2437, 0.000000e+00
  %2440 = select i1 %2439, float 0.000000e+00, float %2438
  %2441 = fcmp ogt float %2437, 0x3BC79CA100000000
  br i1 %2441, label %2442, label %2511
; <label>:2442
  %2443 = fmul float %2435, %2440
  %2444 = fmul float %2433, %2440
  %2445 = fadd float %2444, 0xBFE658B440000000
  %2446 = fadd float %2443, 0xBF94F7B200000000
  %2447 = call float @dx.op.dot2.f32(i32 54, float %2445, float %2446, float %2445, float %2446), !dx.precise !29
  %2448 = fcmp ugt float %2447, 0x3D06849B80000000
  br i1 %2448, label %2449, label %2511
; <label>:2449
  %2450 = call float @dx.op.dot2.f32(i32 54, float 0xBFA6789E80000000, float 0xBF7BE1A820000000, float %2445, float %2446), !dx.precise !29
  %2451 = fcmp ogt float %2450, 0x3E45798EE0000000
  %2452 = call float @dx.op.dot2.f32(i32 54, float 0xBF800474E0000000, float 0xBF818A00A0000000, float %2445, float %2446), !dx.precise !29
  %2453 = fcmp ogt float %2452, 0x3E45798EE0000000
  %2454 = or i1 %2451, %2453
  %2455 = call float @dx.op.dot2.f32(i32 54, float 0xBF43CAB820000000, float 0xBF8043E540000000, float %2445, float %2446), !dx.precise !29
  %2456 = fcmp ogt float %2455, 0x3E45798EE0000000
  %2457 = or i1 %2454, %2456
  %2458 = call float @dx.op.dot2.f32(i32 54, float 0.000000e+00, float 0xBFB4B19A40000000, float %2445, float %2446), !dx.precise !29
  %2459 = fcmp ogt float %2458, 0x3E45798EE0000000
  %2460 = or i1 %2457, %2459
  %2461 = call float @dx.op.dot2.f32(i32 54, float 0x3FEE83DDE0000000, float 0x3FD3A63740000000, float %2445, float %2446), !dx.precise !29
  %2462 = fcmp ogt float %2461, 0x3E45798EE0000000
  %2463 = or i1 %2460, %2462
  %2464 = call float @dx.op.dot2.f32(i32 54, float 0xBFAF375420000000, float 0x3F9439DE40000000, float %2445, float %2446), !dx.precise !29
  %2465 = fcmp ogt float %2464, 0x3E45798EE0000000
  %2466 = or i1 %2463, %2465
  %2467 = call float @dx.op.dot2.f32(i32 54, float 0xBFBB5D7880000000, float 0x3F70870120000000, float %2445, float %2446), !dx.precise !29
  %2468 = fcmp ogt float %2467, 0x3E45798EE0000000
  %2469 = or i1 %2466, %2468
  br i1 %2469, label %2470, label %2500
; <label>:2470
  %2471 = fdiv float 1.000000e+00, %2450
  %2472 = fmul float %2471, 0x3F7AA370A0000000
  %2473 = select i1 %2451, float %2472, float 0x4415AF1D80000000
  %2474 = call float @dx.op.binary.f32(i32 36, float 0x4415AF1D80000000, float %2473), !dx.precise !29
  %2475 = fdiv float 1.000000e+00, %2452
  %2476 = fmul float %2475, 0x3F512FD880000000
  %2477 = select i1 %2453, float %2476, float 0x4415AF1D80000000
  %2478 = call float @dx.op.binary.f32(i32 36, float %2474, float %2477), !dx.precise !29
  %2479 = fdiv float 1.000000e+00, %2455
  %2480 = fmul float %2479, 0x3F2B392800000000
  %2481 = select i1 %2456, float %2480, float 0x4415AF1D80000000
  %2482 = call float @dx.op.binary.f32(i32 36, float %2478, float %2481), !dx.precise !29
  %2483 = fdiv float 1.000000e+00, %2458
  %2484 = fmul float %2483, 0x3F5B1FF300000000
  %2485 = select i1 %2459, float %2484, float 0x4415AF1D80000000
  %2486 = call float @dx.op.binary.f32(i32 36, float %2482, float %2485), !dx.precise !29
  %2487 = fdiv float 1.000000e+00, %2461
  %2488 = fmul float %2487, 0x3FD02881C0000000
  %2489 = select i1 %2462, float %2488, float 0x4415AF1D80000000
  %2490 = call float @dx.op.binary.f32(i32 36, float %2486, float %2489), !dx.precise !29
  %2491 = fdiv float 1.000000e+00, %2464
  %2492 = fmul float %2491, 0x3F98C70760000000
  %2493 = select i1 %2465, float %2492, float 0x4415AF1D80000000
  %2494 = call float @dx.op.binary.f32(i32 36, float %2490, float %2493), !dx.precise !29
  %2495 = fdiv float 1.000000e+00, %2467
  %2496 = fmul float %2495, 0x3F9470F360000000
  %2497 = select i1 %2468, float %2496, float 0x4415AF1D80000000
  %2498 = call float @dx.op.binary.f32(i32 36, float %2494, float %2497), !dx.precise !29
  %2499 = call float @dx.op.binary.f32(i32 35, float %2498, float 0.000000e+00), !dx.precise !29
  br label %2500
; <label>:2500
  %2501 = phi float [ %2499, %2470 ], [ 0x4415AF1D80000000, %2449 ]
  %2502 = call float @dx.op.binary.f32(i32 36, float 1.000000e+00, float %2501), !dx.precise !29
  %2503 = fmul float %2445, %2502
  %2504 = fmul float %2446, %2502
  %2505 = fadd float %2503, 0x3FE658B440000000
  %2506 = fadd float %2504, 0x3F94F7B200000000
  %2507 = fsub float 1.000000e+00, %2505
  %2508 = fmul float %2437, %2505
  %2509 = fmul float %2437, %2507
  %2510 = fmul float %2437, %2506
  br label %2511
; <label>:2511
  %2512 = phi float [ %2508, %2500 ], [ %2433, %2442 ], [ %2433, %2130 ]
  %2513 = phi float [ %2509, %2500 ], [ %2434, %2442 ], [ %2434, %2130 ]
  %2514 = phi float [ %2510, %2500 ], [ %2435, %2442 ], [ 0.000000e+00, %2130 ]
  %2515 = fadd float %2512, %2513
  %2516 = call float @dx.op.binary.f32(i32 35, float %2515, float 0.000000e+00), !dx.precise !29
  %2517 = fdiv float 1.000000e+00, %2516
  %2518 = fcmp oeq float %2516, 0.000000e+00
  %2519 = select i1 %2518, float 0.000000e+00, float %2517
  %2520 = fcmp ogt float %2516, 0x3BC79CA100000000
  br i1 %2520, label %2521, label %2698
; <label>:2521
  %2522 = fmul float %2514, %2519
  %2523 = fmul float %2512, %2519
  %2524 = fadd float %2523, 0xBFE658B440000000
  %2525 = fadd float %2522, 0xBF94F7B200000000
  %2526 = call float @dx.op.dot2.f32(i32 54, float %2524, float %2525, float %2524, float %2525), !dx.precise !29
  %2527 = fcmp ugt float %2526, 0x3D06849B80000000
  br i1 %2527, label %2528, label %2698
; <label>:2528
  %2529 = fmul float %2524, 0x3F62685EE0000000
  %2530 = fmul float %2525, 0x3FD5531480000000
  %2531 = fsub float %2530, %2529
  %2532 = call float @dx.op.unary.f32(i32 6, float %2531), !dx.precise !29
  %2533 = fcmp ugt float %2532, 0x3BC79CA100000000
  br i1 %2533, label %2534, label %2547
; <label>:2534
  %2535 = fdiv float 0xBF7ADAF680000000, %2531
  %2536 = fmul float %2525, 0x3FCC171A00000000
  %2537 = fmul float %2524, 0x3F92A26200000000
  %2538 = fadd float %2536, %2537
  %2539 = fdiv float %2538, %2531
  %2540 = fcmp olt float %2535, 0.000000e+00
  %2541 = fcmp olt float %2539, 0.000000e+00
  %2542 = or i1 %2540, %2541
  %2543 = fcmp ogt float %2539, 1.000000e+00
  %2544 = or i1 %2543, %2542
  %2545 = xor i1 %2544, true
  %2546 = select i1 %2544, float 0.000000e+00, float %2535
  br label %2547
; <label>:2547
  %2548 = phi i1 [ false, %2528 ], [ %2545, %2534 ]
  %2549 = phi float [ 0.000000e+00, %2528 ], [ %2546, %2534 ]
  br i1 %2548, label %2550, label %2552
; <label>:2550
  %2551 = call float @dx.op.binary.f32(i32 36, float 0x47EFFFFFE0000000, float %2549), !dx.precise !29
  br label %2552
; <label>:2552
  %2553 = phi float [ %2551, %2550 ], [ 0x47EFFFFFE0000000, %2547 ]
  %2554 = phi i32 [ 1, %2550 ], [ 0, %2547 ]
  %2555 = fmul float %2524, 0x3FDCC03E20000000
  %2556 = fmul float %2525, 0x3FBE05E080000000
  %2557 = fadd float %2555, %2556
  %2558 = call float @dx.op.unary.f32(i32 6, float %2557), !dx.precise !29
  %2559 = fcmp ugt float %2558, 0x3BC79CA100000000
  br i1 %2559, label %2560, label %2573
; <label>:2560
  %2561 = fdiv float 0xBFAB638C80000000, %2557
  %2562 = fmul float %2525, 0x3FBD1E1E00000000
  %2563 = fmul float %2524, 0x3F94EF6DE0000000
  %2564 = fsub float %2563, %2562
  %2565 = fdiv float %2564, %2557
  %2566 = fcmp olt float %2561, 0.000000e+00
  %2567 = fcmp olt float %2565, 0.000000e+00
  %2568 = or i1 %2566, %2567
  %2569 = fcmp ogt float %2565, 1.000000e+00
  %2570 = or i1 %2569, %2568
  %2571 = xor i1 %2570, true
  %2572 = select i1 %2570, float 0.000000e+00, float %2561
  br label %2573
; <label>:2573
  %2574 = phi i1 [ false, %2552 ], [ %2571, %2560 ]
  %2575 = phi float [ 0.000000e+00, %2552 ], [ %2572, %2560 ]
  br i1 %2574, label %2576, label %2578
; <label>:2576
  %2577 = call float @dx.op.binary.f32(i32 36, float %2553, float %2575), !dx.precise !29
  br label %2578
; <label>:2578
  %2579 = phi float [ %2577, %2576 ], [ %2553, %2573 ]
  %2580 = phi i32 [ 1, %2576 ], [ %2554, %2573 ]
  %2581 = fmul float %2524, 0xBFDC9B6D60000000
  %2582 = fmul float %2525, 0x3FDCD48CA0000000
  %2583 = fsub float %2581, %2582
  %2584 = call float @dx.op.unary.f32(i32 6, float %2583), !dx.precise !29
  %2585 = fcmp ugt float %2584, 0x3BC79CA100000000
  br i1 %2585, label %2586, label %2599
; <label>:2586
  %2587 = fdiv float 0xBFB7036B20000000, %2583
  %2588 = fmul float %2525, 0xBFCD91FF40000000
  %2589 = fmul float %2524, 0x3FDB714740000000
  %2590 = fsub float %2588, %2589
  %2591 = fdiv float %2590, %2583
  %2592 = fcmp olt float %2587, 0.000000e+00
  %2593 = fcmp olt float %2591, 0.000000e+00
  %2594 = or i1 %2592, %2593
  %2595 = fcmp ogt float %2591, 1.000000e+00
  %2596 = or i1 %2595, %2594
  %2597 = xor i1 %2596, true
  %2598 = select i1 %2596, float 0.000000e+00, float %2587
  br label %2599
; <label>:2599
  %2600 = phi i1 [ false, %2578 ], [ %2597, %2586 ]
  %2601 = phi float [ 0.000000e+00, %2578 ], [ %2598, %2586 ]
  br i1 %2600, label %2602, label %2604
; <label>:2602
  %2603 = call float @dx.op.binary.f32(i32 36, float %2579, float %2601), !dx.precise !29
  br label %2604
; <label>:2604
  %2605 = phi float [ %2603, %2602 ], [ %2579, %2599 ]
  %2606 = phi i32 [ 1, %2602 ], [ %2580, %2599 ]
  %2607 = icmp ne i32 %2606, 0
  %2608 = icmp eq i32 %2606, 0
  br i1 %2608, label %2611, label %2609
; <label>:2609
  %2610 = call float @dx.op.binary.f32(i32 35, float %2605, float 0.000000e+00), !dx.precise !29
  br label %2611
; <label>:2611
  %2612 = phi float [ %2610, %2609 ], [ 0.000000e+00, %2604 ]
  %2613 = call float @dx.op.dot2.f32(i32 54, float 0xBFA6789E80000000, float 0xBF7BE1A820000000, float %2524, float %2525), !dx.precise !29
  %2614 = fcmp ogt float %2613, 0x3E45798EE0000000
  %2615 = call float @dx.op.dot2.f32(i32 54, float 0xBF800474E0000000, float 0xBF818A00A0000000, float %2524, float %2525), !dx.precise !29
  %2616 = fcmp ogt float %2615, 0x3E45798EE0000000
  %2617 = or i1 %2614, %2616
  %2618 = call float @dx.op.dot2.f32(i32 54, float 0xBF43CAB820000000, float 0xBF8043E540000000, float %2524, float %2525), !dx.precise !29
  %2619 = fcmp ogt float %2618, 0x3E45798EE0000000
  %2620 = or i1 %2617, %2619
  %2621 = call float @dx.op.dot2.f32(i32 54, float 0.000000e+00, float 0xBFB4B19A40000000, float %2524, float %2525), !dx.precise !29
  %2622 = fcmp ogt float %2621, 0x3E45798EE0000000
  %2623 = or i1 %2620, %2622
  %2624 = call float @dx.op.dot2.f32(i32 54, float 0x3FEE83DDE0000000, float 0x3FD3A63740000000, float %2524, float %2525), !dx.precise !29
  %2625 = fcmp ogt float %2624, 0x3E45798EE0000000
  %2626 = or i1 %2623, %2625
  %2627 = call float @dx.op.dot2.f32(i32 54, float 0xBFAF375420000000, float 0x3F9439DE40000000, float %2524, float %2525), !dx.precise !29
  %2628 = fcmp ogt float %2627, 0x3E45798EE0000000
  %2629 = or i1 %2626, %2628
  %2630 = call float @dx.op.dot2.f32(i32 54, float 0xBFBB5D7880000000, float 0x3F70870120000000, float %2524, float %2525), !dx.precise !29
  %2631 = fcmp ogt float %2630, 0x3E45798EE0000000
  %2632 = or i1 %2629, %2631
  br i1 %2632, label %2633, label %2663
; <label>:2633
  %2634 = fdiv float 1.000000e+00, %2613
  %2635 = fmul float %2634, 0x3F7AA370A0000000
  %2636 = select i1 %2614, float %2635, float 0x4415AF1D80000000
  %2637 = call float @dx.op.binary.f32(i32 36, float 0x4415AF1D80000000, float %2636), !dx.precise !29
  %2638 = fdiv float 1.000000e+00, %2615
  %2639 = fmul float %2638, 0x3F512FD880000000
  %2640 = select i1 %2616, float %2639, float 0x4415AF1D80000000
  %2641 = call float @dx.op.binary.f32(i32 36, float %2637, float %2640), !dx.precise !29
  %2642 = fdiv float 1.000000e+00, %2618
  %2643 = fmul float %2642, 0x3F2B392800000000
  %2644 = select i1 %2619, float %2643, float 0x4415AF1D80000000
  %2645 = call float @dx.op.binary.f32(i32 36, float %2641, float %2644), !dx.precise !29
  %2646 = fdiv float 1.000000e+00, %2621
  %2647 = fmul float %2646, 0x3F5B1FF300000000
  %2648 = select i1 %2622, float %2647, float 0x4415AF1D80000000
  %2649 = call float @dx.op.binary.f32(i32 36, float %2645, float %2648), !dx.precise !29
  %2650 = fdiv float 1.000000e+00, %2624
  %2651 = fmul float %2650, 0x3FD02881C0000000
  %2652 = select i1 %2625, float %2651, float 0x4415AF1D80000000
  %2653 = call float @dx.op.binary.f32(i32 36, float %2649, float %2652), !dx.precise !29
  %2654 = fdiv float 1.000000e+00, %2627
  %2655 = fmul float %2654, 0x3F98C70760000000
  %2656 = select i1 %2628, float %2655, float 0x4415AF1D80000000
  %2657 = call float @dx.op.binary.f32(i32 36, float %2653, float %2656), !dx.precise !29
  %2658 = fdiv float 1.000000e+00, %2630
  %2659 = fmul float %2658, 0x3F9470F360000000
  %2660 = select i1 %2631, float %2659, float 0x4415AF1D80000000
  %2661 = call float @dx.op.binary.f32(i32 36, float %2657, float %2660), !dx.precise !29
  %2662 = call float @dx.op.binary.f32(i32 35, float %2661, float 0.000000e+00), !dx.precise !29
  br label %2663
; <label>:2663
  %2664 = phi float [ %2662, %2633 ], [ 0x4415AF1D80000000, %2611 ]
  %2665 = select i1 %2607, float %2612, float %2664
  %2666 = call float @dx.op.unary.f32(i32 7, float %2665), !dx.precise !29
  %2667 = call float @dx.op.binary.f32(i32 36, float %2665, float %2664), !dx.precise !29
  %2668 = call float @dx.op.binary.f32(i32 35, float %2667, float 0.000000e+00), !dx.precise !29
  %2669 = call float @dx.op.binary.f32(i32 35, float %2664, float %2668), !dx.precise !29
  %2670 = call float @dx.op.binary.f32(i32 35, float %2668, float 0.000000e+00), !dx.precise !29
  %2671 = call float @dx.op.binary.f32(i32 35, float %2669, float %2670), !dx.precise !29
  %2672 = fmul float %2671, %2671
  %2673 = fmul float %2670, %2670
  %2674 = fmul float %2673, %2672
  %2675 = fsub float %2672, %2673
  %2676 = call float @dx.op.tertiary.f32(i32 46, float 1.000000e+00, float %2675, float %2674), !dx.precise !29
  %2677 = fmul float %2670, %2671
  %2678 = call float @dx.op.binary.f32(i32 35, float %2676, float 0x3BC79CA100000000), !dx.precise !29
  %2679 = call float @dx.op.unary.f32(i32 25, float %2678), !dx.precise !29
  %2680 = fmul float %2677, %2679
  %2681 = call float @dx.op.unary.f32(i32 7, float %2680), !dx.precise !29
  %2682 = fsub float 1.000000e+00, %2666
  %2683 = fadd float %2682, 0x3FB47AE140000000
  %2684 = fdiv float %2682, %2683
  %2685 = fcmp oeq float %2683, 0.000000e+00
  %2686 = select i1 %2685, float 0.000000e+00, float %2684
  %2687 = fsub float %2681, %2666
  %2688 = fmul float %2687, %2686
  %2689 = fadd float %2666, %2688
  %2690 = fmul float %2524, %2689
  %2691 = fmul float %2525, %2689
  %2692 = fadd float %2690, 0x3FE658B440000000
  %2693 = fadd float %2691, 0x3F94F7B200000000
  %2694 = fsub float 1.000000e+00, %2692
  %2695 = fmul float %2516, %2692
  %2696 = fmul float %2516, %2694
  %2697 = fmul float %2516, %2693
  br label %2698
; <label>:2698
  %2699 = phi float [ %2695, %2663 ], [ %2512, %2521 ], [ %2512, %2511 ]
  %2700 = phi float [ %2696, %2663 ], [ %2513, %2521 ], [ %2513, %2511 ]
  %2701 = phi float [ %2697, %2663 ], [ %2514, %2521 ], [ 0.000000e+00, %2511 ]
  %2702 = fmul float %2699, 0x3FC87F2600000000
  %2703 = fmul float %2700, 0x3FC4F5D740000000
  %2704 = fmul float %2701, 0x3FBAAD67E0000000
  %2705 = fdiv float %2702, 0x3FE613AEE0000000
  %2706 = fdiv float %2703, 0x3FD64AE7E0000000
  %2707 = fdiv float %2704, 0x3FA30698E0000000
  %2708 = fmul float %2705, 0x3FFCFBC0A0000000
  %2709 = call float @dx.op.tertiary.f32(i32 46, float 0xBFF4EE2E00000000, float %2706, float %2708), !dx.precise !29
  %2710 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD7B768E0000000, float %2707, float %2709), !dx.precise !29
  %2711 = fmul float %2705, 0x3FE36BD3A0000000
  %2712 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDA9E3560000000, float %2706, float %2711), !dx.precise !29
  %2713 = call float @dx.op.tertiary.f32(i32 46, float 0xBFA4EA1020000000, float %2707, float %2712), !dx.precise !29
  %2714 = fmul float %2705, 0xBFAE944860000000
  %2715 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB63B3480000000, float %2706, float %2714), !dx.precise !29
  %2716 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFDAB7760000000, float %2707, float %2715), !dx.precise !29
  %2717 = fmul float %2710, 0x4009ED81A0000000
  %2718 = call float @dx.op.tertiary.f32(i32 46, float 0xBFF8991F20000000, float %2713, float %2717), !dx.precise !29
  %2719 = call float @dx.op.tertiary.f32(i32 46, float 0xBFDFE93D20000000, float %2716, float %2718), !dx.precise !29
  %2720 = fmul float %2710, 0xBFEF040B40000000
  %2721 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFE03F680000000, float %2713, float %2720), !dx.precise !29
  %2722 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA546B460000000, float %2716, float %2721), !dx.precise !29
  %2723 = fmul float %2710, 0x3FAC7B8BC0000000
  %2724 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCA1BEAC0000000, float %2713, float %2723), !dx.precise !29
  %2725 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E95B00000000, float %2716, float %2724), !dx.precise !29
  br label %3694
; <label>:2726
  %2727 = call float @dx.op.unary.f32(i32 26, float %1878), !dx.precise !29
  %2728 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 1)
  %2729 = extractvalue %dx.types.CBufRet.f32 %2728, 0
  %2730 = extractvalue %dx.types.CBufRet.f32 %2728, 1
  %2731 = extractvalue %dx.types.CBufRet.f32 %2728, 2
  %2732 = extractvalue %dx.types.CBufRet.f32 %2728, 3
  %2733 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %2734 = extractvalue %dx.types.CBufRet.f32 %2733, 0
  %2735 = extractvalue %dx.types.CBufRet.f32 %2733, 1
  %2736 = fadd float %2735, -1.000000e+00
  %2737 = fsub float -0.000000e+00, %2736
  %2738 = extractvalue %dx.types.CBufRet.f32 %2733, 2
  %2739 = extractvalue %dx.types.CBufRet.f32 %2733, 3
  %2740 = call float @dx.op.unary.f32(i32 7, float %2739), !dx.precise !29
  %2741 = call float @dx.op.unary.f32(i32 23, float %2740), !dx.precise !29
  %2742 = fmul float %2741, 1.000000e+01
  %2743 = call float @dx.op.unary.f32(i32 21, float %2742), !dx.precise !29
  %2744 = fmul float %2743, 0x3FB99999A0000000
  %2745 = extractvalue %dx.types.CBufRet.f32 %1877, 3
  %2746 = fcmp ogt float %2745, 5.000000e-01
  %2747 = extractvalue %dx.types.CBufRet.f32 %1877, 2
  %2748 = call float @dx.op.unary.f32(i32 26, float %2747), !dx.precise !29
  %2749 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 3)
  %2750 = extractvalue %dx.types.CBufRet.f32 %2749, 0
  %2751 = fcmp une float %2727, 0.000000e+00
  br i1 %2751, label %2752, label %2779, !dx.controlflow.hints !30
; <label>:2752
  %2753 = call float @dx.op.unary.f32(i32 6, float %2727), !dx.precise !29
  %2754 = fcmp oeq float %2753, 1.000000e+00
  %2755 = select i1 %2754, float 0x40019999A0000000, float 0x4003333340000000
  %2756 = fcmp ogt float %2727, 0.000000e+00
  %2757 = call float @dx.op.unary.f32(i32 23, float %80), !dx.precise !29
  br i1 %2756, label %2758, label %2769
; <label>:2758
  %2759 = fdiv float 1.000000e+00, %2755
  %2760 = fmul float %2757, %2759
  %2761 = call float @dx.op.unary.f32(i32 21, float %2760), !dx.precise !29
  %2762 = call float @dx.op.tertiary.f32(i32 46, float %2761, float 0x3FEE54EDE0000000, float 0x3FAAB12340000000), !dx.precise !29
  %2763 = call float @dx.op.unary.f32(i32 23, float %2762), !dx.precise !29
  %2764 = fmul float %2763, 0x4003333340000000
  %2765 = call float @dx.op.unary.f32(i32 21, float %2764), !dx.precise !29
  %2766 = fdiv float %2761, 0x4029D70A40000000
  %2767 = fcmp ole float %2761, 0x3FA4B5DCC0000000
  %2768 = select i1 %2767, float %2766, float %2765
  br label %2779
; <label>:2769
  %2770 = fmul float %2757, 0x3FDAAAAAA0000000
  %2771 = call float @dx.op.unary.f32(i32 21, float %2770), !dx.precise !29
  %2772 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E147A0000000, float %2771, float 0xBFAC28F5C0000000), !dx.precise !29
  %2773 = fmul float %80, 0x4029D70A40000000
  %2774 = fcmp ole float %80, 0x3F69A5C380000000
  %2775 = select i1 %2774, float %2773, float %2772
  %2776 = call float @dx.op.unary.f32(i32 23, float %2775), !dx.precise !29
  %2777 = fmul float %2755, %2776
  %2778 = call float @dx.op.unary.f32(i32 21, float %2777), !dx.precise !29
  br label %2779
; <label>:2779
  %2780 = phi float [ %80, %2726 ], [ %2768, %2758 ], [ %2778, %2769 ]
  %2781 = fmul float %2780, 1.000000e+02
  %2782 = fdiv float %2781, 1.000000e+02
  %2783 = call float @dx.op.dot3.f32(i32 55, float %1873, float %1874, float %1875, float 0x3FCB37C140000000, float 0x3FE6E2A960000000, float 0x3FB27B3220000000), !dx.precise !29
  %2784 = fmul float %2729, %2783
  %2785 = fcmp une float %2730, 1.000000e+00
  br i1 %2785, label %2786, label %2839, !dx.controlflow.hints !31
; <label>:2786
  %2787 = fcmp ogt float %2730, 1.000000e+00
  br i1 %2787, label %2788, label %2810, !dx.controlflow.hints !32
; <label>:2788
  %2789 = fcmp ogt float %2784, 0x3FC70A3D80000000
  %2790 = fdiv float %2784, 0x3FC70A3D80000000
  %2791 = call float @dx.op.unary.f32(i32 23, float %2790), !dx.precise !29
  br i1 %2789, label %2792, label %2795
; <label>:2792
  %2793 = fdiv float %2791, 0x4003CA9C60000000
  %2794 = call float @dx.op.unary.f32(i32 7, float %2793), !dx.precise !29
  br label %2795
; <label>:2795
  %2796 = phi float [ %2794, %2792 ], [ 0.000000e+00, %2788 ]
  %2797 = fmul float %2796, %2796
  %2798 = fmul float %2796, %2797
  %2799 = fmul float %2796, 6.000000e+00
  %2800 = fadd float %2799, -1.500000e+01
  %2801 = fmul float %2796, %2800
  %2802 = fadd float %2801, 1.000000e+01
  %2803 = fmul float %2798, %2802
  %2804 = fmul float %2730, %2791
  %2805 = call float @dx.op.unary.f32(i32 21, float %2804), !dx.precise !29
  %2806 = fmul float %2805, 0x3FC70A3D80000000
  %2807 = fsub float %2806, %2784
  %2808 = fmul float %2807, %2803
  %2809 = fadd float %2784, %2808
  br label %2839
; <label>:2810
  %2811 = fcmp olt float %2730, 1.000000e+00
  br i1 %2811, label %2812, label %2839
; <label>:2812
  %2813 = fsub float 2.000000e+00, %2730
  %2814 = fdiv float %2784, 0x3FC70A3D80000000
  %2815 = call float @dx.op.unary.f32(i32 23, float %2814), !dx.precise !29
  %2816 = fmul float %2813, %2815
  %2817 = call float @dx.op.unary.f32(i32 21, float %2816), !dx.precise !29
  %2818 = fmul float %2817, 0x3FC70A3D80000000
  %2819 = fcmp ogt float %2784, 0x3FC70A3D80000000
  br i1 %2819, label %2820, label %2823
; <label>:2820
  %2821 = fdiv float %2815, 0x4003CA9C60000000
  %2822 = call float @dx.op.unary.f32(i32 7, float %2821), !dx.precise !29
  br label %2823
; <label>:2823
  %2824 = phi float [ %2822, %2820 ], [ 0.000000e+00, %2812 ]
  %2825 = fmul float %2824, %2824
  %2826 = fmul float %2824, %2825
  %2827 = fmul float %2824, 6.000000e+00
  %2828 = fadd float %2827, -1.500000e+01
  %2829 = fmul float %2824, %2828
  %2830 = fadd float %2829, 1.000000e+01
  %2831 = fmul float %2826, %2830
  %2832 = fsub float %2818, %2784
  %2833 = fmul float %2832, %2831
  %2834 = fadd float %2784, %2833
  %2835 = fmul float %2784, %2784
  %2836 = fdiv float %2835, %2834
  %2837 = fcmp oeq float %2834, 0.000000e+00
  %2838 = select i1 %2837, float %2784, float %2836
  br label %2839
; <label>:2839
  %2840 = phi float [ %2784, %2779 ], [ %2809, %2795 ], [ %2838, %2823 ], [ %2784, %2810 ]
  %2841 = fcmp oeq float %2731, 1.000000e+00
  br i1 %2841, label %2906, label %2842, !dx.controlflow.hints !33
; <label>:2842
  %2843 = fdiv float %2840, 0x3FC70A3D80000000
  %2844 = call float @dx.op.binary.f32(i32 35, float %2843, float 0.000000e+00), !dx.precise !29
  %2845 = fmul float %2840, 0x3FC70A3D80000000
  %2846 = fdiv float %2845, %2844
  %2847 = fcmp oeq float %2844, 0.000000e+00
  %2848 = select i1 %2847, float 0.000000e+00, float %2846
  %2849 = fcmp ogt float %2731, 1.000000e+00
  %2850 = call float @dx.op.unary.f32(i32 23, float %2844), !dx.precise !29
  %2851 = fcmp ogt float %2840, 0x3F870A3D80000000
  br i1 %2849, label %2852, label %2877, !dx.controlflow.hints !34
; <label>:2852
  %2853 = fmul float %2731, %2850
  %2854 = call float @dx.op.unary.f32(i32 21, float %2853), !dx.precise !29
  %2855 = fdiv float %2845, %2854
  %2856 = fcmp oeq float %2854, 0.000000e+00
  %2857 = fadd float %2855, 1.000000e+00
  %2858 = select i1 %2856, float 1.000000e+00, float %2857
  %2859 = fmul float %2840, %2858
  %2860 = fadd float %2848, 1.000000e+00
  %2861 = fmul float %2840, %2860
  br i1 %2851, label %2862, label %2866
; <label>:2862
  %2863 = call float @dx.op.unary.f32(i32 23, float %2843), !dx.precise !29
  %2864 = fmul float %2863, -2.500000e-01
  %2865 = call float @dx.op.unary.f32(i32 7, float %2864), !dx.precise !29
  br label %2866
; <label>:2866
  %2867 = phi float [ %2865, %2862 ], [ 1.000000e+00, %2852 ]
  %2868 = fmul float %2867, %2867
  %2869 = fmul float %2867, %2868
  %2870 = fmul float %2867, 6.000000e+00
  %2871 = fadd float %2870, -1.500000e+01
  %2872 = fmul float %2867, %2871
  %2873 = fadd float %2872, 1.000000e+01
  %2874 = fmul float %2869, %2873
  %2875 = fsub float %2859, %2861
  %2876 = fmul float %2875, %2874
  br label %2903
; <label>:2877
  %2878 = fsub float 2.000000e+00, %2731
  %2879 = fmul float %2878, %2850
  %2880 = call float @dx.op.unary.f32(i32 21, float %2879), !dx.precise !29
  %2881 = fdiv float %2845, %2880
  %2882 = fcmp oeq float %2880, 0.000000e+00
  %2883 = fsub float 1.000000e+00, %2881
  %2884 = select i1 %2882, float 1.000000e+00, float %2883
  %2885 = fmul float %2840, %2884
  %2886 = fsub float 1.000000e+00, %2848
  %2887 = fmul float %2840, %2886
  br i1 %2851, label %2888, label %2892
; <label>:2888
  %2889 = call float @dx.op.unary.f32(i32 23, float %2843), !dx.precise !29
  %2890 = fmul float %2889, -2.500000e-01
  %2891 = call float @dx.op.unary.f32(i32 7, float %2890), !dx.precise !29
  br label %2892
; <label>:2892
  %2893 = phi float [ %2891, %2888 ], [ 1.000000e+00, %2877 ]
  %2894 = fmul float %2893, %2893
  %2895 = fmul float %2893, %2894
  %2896 = fmul float %2893, 6.000000e+00
  %2897 = fadd float %2896, -1.500000e+01
  %2898 = fmul float %2893, %2897
  %2899 = fadd float %2898, 1.000000e+01
  %2900 = fmul float %2895, %2899
  %2901 = fsub float %2885, %2887
  %2902 = fmul float %2901, %2900
  br label %2903
; <label>:2903
  %2904 = phi float [ %2876, %2866 ], [ %2902, %2892 ]
  %2905 = fadd float %2840, %2904
  br label %2906
; <label>:2906
  %2907 = phi float [ %2840, %2839 ], [ %2905, %2903 ]
  br i1 %2746, label %2908, label %2915, !dx.controlflow.hints !35
; <label>:2908
  %2909 = fcmp ogt float %2783, 0.000000e+00
  %2910 = fdiv float %2907, %2783
  %2911 = select i1 %2909, float %2910, float 0.000000e+00
  %2912 = fmul float %1873, %2911
  %2913 = fmul float %1874, %2911
  %2914 = fmul float %1875, %2911
  br label %2915
; <label>:2915
  %2916 = phi float [ %2912, %2908 ], [ %1873, %2906 ]
  %2917 = phi float [ %2913, %2908 ], [ %1874, %2906 ]
  %2918 = phi float [ %2914, %2908 ], [ %1875, %2906 ]
  %2919 = fmul float %2744, 4.000000e+00
  %2920 = fadd float %2919, %2782
  %2921 = fmul float %2782, %2920
  %2922 = call float @dx.op.unary.f32(i32 24, float %2921), !dx.precise !29
  %2923 = fadd float %2782, %2922
  %2924 = fmul float %2923, 5.000000e-01
  %2925 = call float @dx.op.unary.f32(i32 23, float %2782), !dx.precise !29
  %2926 = fmul float %2925, 0x3FE62E4300000000
  %2927 = fdiv float %2926, 0x40126BB1C0000000
  %2928 = fmul float %2927, 1.280000e+02
  %2929 = fadd float %2928, 1.280000e+02
  %2930 = fdiv float %2929, %2924
  %2931 = fadd float %2930, 1.000000e+00
  %2932 = fdiv float %2930, %2931
  %2933 = call float @dx.op.unary.f32(i32 23, float %2932), !dx.precise !29
  %2934 = fmul float %2732, %2933
  %2935 = call float @dx.op.unary.f32(i32 21, float %2934), !dx.precise !29
  %2936 = fdiv float %2924, %2935
  %2937 = fdiv float %2926, 0x3FE62E4300000000
  %2938 = fmul float %2937, 0.000000e+00
  %2939 = fadd float %2938, 1.000000e+00
  %2940 = fmul float %2939, 0x3FC70A3D80000000
  %2941 = fadd float %2919, %2940
  %2942 = fmul float %2940, %2941
  %2943 = call float @dx.op.unary.f32(i32 24, float %2942), !dx.precise !29
  %2944 = fadd float %2943, %2940
  %2945 = fmul float %2944, 5.000000e-01
  %2946 = fdiv float 1.000000e+00, %2732
  %2947 = fdiv float %2945, %2936
  %2948 = call float @dx.op.unary.f32(i32 23, float %2947), !dx.precise !29
  %2949 = fmul float %2946, %2948
  %2950 = call float @dx.op.unary.f32(i32 21, float %2949), !dx.precise !29
  %2951 = fmul float %2924, %2950
  %2952 = fsub float -0.000000e+00, %2951
  %2953 = fadd float %2950, -1.000000e+00
  %2954 = fdiv float %2952, %2953
  %2955 = fdiv float 0x3FC70A3D80000000, %2954
  %2956 = fmul float %2924, %2955
  %2957 = fadd float %2930, %2955
  %2958 = fdiv float %2930, %2957
  %2959 = call float @dx.op.unary.f32(i32 23, float %2958), !dx.precise !29
  %2960 = fmul float %2732, %2959
  %2961 = call float @dx.op.unary.f32(i32 21, float %2960), !dx.precise !29
  %2962 = fdiv float %2924, %2961
  br i1 %2746, label %2963, label %3003, !dx.controlflow.hints !36
; <label>:2963
  %2964 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2916), !dx.precise !29
  %2965 = fadd float %2916, %2956
  %2966 = fdiv float %2964, %2965
  %2967 = call float @dx.op.unary.f32(i32 23, float %2966), !dx.precise !29
  %2968 = fmul float %2732, %2967
  %2969 = call float @dx.op.unary.f32(i32 21, float %2968), !dx.precise !29
  %2970 = fmul float %2962, %2969
  %2971 = fmul float %2970, %2970
  %2972 = fadd float %2744, %2970
  %2973 = fdiv float %2971, %2972
  %2974 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2973), !dx.precise !29
  %2975 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2917), !dx.precise !29
  %2976 = fadd float %2917, %2956
  %2977 = fdiv float %2975, %2976
  %2978 = call float @dx.op.unary.f32(i32 23, float %2977), !dx.precise !29
  %2979 = fmul float %2732, %2978
  %2980 = call float @dx.op.unary.f32(i32 21, float %2979), !dx.precise !29
  %2981 = fmul float %2962, %2980
  %2982 = fmul float %2981, %2981
  %2983 = fadd float %2744, %2981
  %2984 = fdiv float %2982, %2983
  %2985 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2984), !dx.precise !29
  %2986 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2918), !dx.precise !29
  %2987 = fadd float %2918, %2956
  %2988 = fdiv float %2986, %2987
  %2989 = call float @dx.op.unary.f32(i32 23, float %2988), !dx.precise !29
  %2990 = fmul float %2732, %2989
  %2991 = call float @dx.op.unary.f32(i32 21, float %2990), !dx.precise !29
  %2992 = fmul float %2962, %2991
  %2993 = fmul float %2992, %2992
  %2994 = fadd float %2744, %2992
  %2995 = fdiv float %2993, %2994
  %2996 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2995), !dx.precise !29
  %2997 = call float @dx.op.binary.f32(i32 35, float %2974, float 0.000000e+00), !dx.precise !29
  %2998 = call float @dx.op.binary.f32(i32 35, float %2985, float 0.000000e+00), !dx.precise !29
  %2999 = call float @dx.op.binary.f32(i32 35, float %2996, float 0.000000e+00), !dx.precise !29
  %3000 = call float @dx.op.binary.f32(i32 36, float %2997, float %2782), !dx.precise !29
  %3001 = call float @dx.op.binary.f32(i32 36, float %2998, float %2782), !dx.precise !29
  %3002 = call float @dx.op.binary.f32(i32 36, float %2999, float %2782), !dx.precise !29
  br label %3023
; <label>:3003
  %3004 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %2907), !dx.precise !29
  %3005 = fadd float %2907, %2956
  %3006 = fdiv float %3004, %3005
  %3007 = call float @dx.op.unary.f32(i32 23, float %3006), !dx.precise !29
  %3008 = fmul float %2732, %3007
  %3009 = call float @dx.op.unary.f32(i32 21, float %3008), !dx.precise !29
  %3010 = fmul float %2962, %3009
  %3011 = fmul float %3010, %3010
  %3012 = fadd float %2744, %3010
  %3013 = fdiv float %3011, %3012
  %3014 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3013), !dx.precise !29
  %3015 = call float @dx.op.binary.f32(i32 35, float %3014, float 0.000000e+00), !dx.precise !29
  %3016 = call float @dx.op.binary.f32(i32 36, float %3015, float %2782), !dx.precise !29
  %3017 = fcmp ogt float %2783, 0.000000e+00
  %3018 = fdiv float %3016, %2783
  %3019 = select i1 %3017, float %3018, float 0.000000e+00
  %3020 = fmul float %1873, %3019
  %3021 = fmul float %1874, %3019
  %3022 = fmul float %1875, %3019
  br label %3023
; <label>:3023
  %3024 = phi float [ %3000, %2963 ], [ %3020, %3003 ]
  %3025 = phi float [ %3001, %2963 ], [ %3021, %3003 ]
  %3026 = phi float [ %3002, %2963 ], [ %3022, %3003 ]
  %3027 = fcmp une float %2738, 0.000000e+00
  %3028 = fcmp une float %2734, 1.000000e+00
  %3029 = or i1 %3028, %3027
  %3030 = fcmp une float %2750, 0.000000e+00
  %3031 = or i1 %3029, %3030
  %3032 = fcmp une float %2736, -0.000000e+00
  %3033 = or i1 %3032, %3031
  br i1 %3033, label %3034, label %3657
; <label>:3034
  %3035 = fcmp oeq float %2748, 1.000000e+00
  br i1 %3030, label %3036, label %3351
; <label>:3036
  br i1 %3035, label %3037, label %3149, !dx.controlflow.hints !37
; <label>:3037
  %3038 = fmul float %3024, 0x3FD3600E20000000
  %3039 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE39373E0000000, float %3025, float %3038), !dx.precise !29
  %3040 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB7218700000000, float %3026, float %3039), !dx.precise !29
  %3041 = fmul float %3024, 0x3FC4BF3BC0000000
  %3042 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6D85BC0000000, float %3025, float %3041), !dx.precise !29
  %3043 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBFAB49E0000000, float %3026, float %3042), !dx.precise !29
  %3044 = fmul float %3024, 0x3FA41D4100000000
  %3045 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC1EE7100000000, float %3025, float %3044), !dx.precise !29
  %3046 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9FDD780000000, float %3026, float %3045), !dx.precise !29
  %3047 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3040), !dx.precise !29
  %3048 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3043), !dx.precise !29
  %3049 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3046), !dx.precise !29
  %3050 = fmul float %3047, 0x3F847AE140000000
  %3051 = fmul float %3048, 0x3F847AE140000000
  %3052 = fmul float %3049, 0x3F847AE140000000
  %3053 = call float @dx.op.unary.f32(i32 23, float %3050), !dx.precise !29
  %3054 = call float @dx.op.unary.f32(i32 23, float %3051), !dx.precise !29
  %3055 = call float @dx.op.unary.f32(i32 23, float %3052), !dx.precise !29
  %3056 = fmul float %3053, 0x3FC4640000000000
  %3057 = fmul float %3054, 0x3FC4640000000000
  %3058 = fmul float %3055, 0x3FC4640000000000
  %3059 = call float @dx.op.unary.f32(i32 21, float %3056), !dx.precise !29
  %3060 = call float @dx.op.unary.f32(i32 21, float %3057), !dx.precise !29
  %3061 = call float @dx.op.unary.f32(i32 21, float %3058), !dx.precise !29
  %3062 = fmul float %3059, 0x4032DA0000000000
  %3063 = fmul float %3060, 0x4032DA0000000000
  %3064 = fmul float %3061, 0x4032DA0000000000
  %3065 = fadd float %3062, 8.359375e-01
  %3066 = fadd float %3063, 8.359375e-01
  %3067 = fadd float %3064, 8.359375e-01
  %3068 = fmul float %3059, 1.868750e+01
  %3069 = fmul float %3060, 1.868750e+01
  %3070 = fmul float %3061, 1.868750e+01
  %3071 = fadd float %3068, 1.000000e+00
  %3072 = fadd float %3069, 1.000000e+00
  %3073 = fadd float %3070, 1.000000e+00
  %3074 = fdiv float %3065, %3071
  %3075 = fdiv float %3066, %3072
  %3076 = fdiv float %3067, %3073
  %3077 = call float @dx.op.unary.f32(i32 23, float %3074), !dx.precise !29
  %3078 = call float @dx.op.unary.f32(i32 23, float %3075), !dx.precise !29
  %3079 = call float @dx.op.unary.f32(i32 23, float %3076), !dx.precise !29
  %3080 = fmul float %3077, 7.884375e+01
  %3081 = fmul float %3078, 7.884375e+01
  %3082 = fmul float %3079, 7.884375e+01
  %3083 = call float @dx.op.unary.f32(i32 21, float %3080), !dx.precise !29
  %3084 = call float @dx.op.unary.f32(i32 21, float %3081), !dx.precise !29
  %3085 = call float @dx.op.unary.f32(i32 21, float %3082), !dx.precise !29
  %3086 = fmul float %3083, 5.000000e-01
  %3087 = call float @dx.op.tertiary.f32(i32 46, float 5.000000e-01, float %3084, float %3086), !dx.precise !29
  %3088 = call float @dx.op.tertiary.f32(i32 46, float 0.000000e+00, float %3085, float %3087), !dx.precise !29
  %3089 = fmul float %3083, 0x3FF9D1B6E0000000
  %3090 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A965080000000, float %3084, float %3089), !dx.precise !29
  %3091 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5AEA60000000, float %3085, float %3090), !dx.precise !29
  %3092 = fmul float %3083, 0x40118322E0000000
  %3093 = call float @dx.op.tertiary.f32(i32 46, float 0xC010FB6EE0000000, float %3084, float %3092), !dx.precise !29
  %3094 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0F68000000000, float %3085, float %3093), !dx.precise !29
  %3095 = fmul float %1873, 0x3FD3600E20000000
  %3096 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE39373E0000000, float %1874, float %3095), !dx.precise !29
  %3097 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB7218700000000, float %1875, float %3096), !dx.precise !29
  %3098 = fmul float %1873, 0x3FC4BF3BC0000000
  %3099 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6D85BC0000000, float %1874, float %3098), !dx.precise !29
  %3100 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBFAB49E0000000, float %1875, float %3099), !dx.precise !29
  %3101 = fmul float %1873, 0x3FA41D4100000000
  %3102 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC1EE7100000000, float %1874, float %3101), !dx.precise !29
  %3103 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9FDD780000000, float %1875, float %3102), !dx.precise !29
  %3104 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3097), !dx.precise !29
  %3105 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3100), !dx.precise !29
  %3106 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3103), !dx.precise !29
  %3107 = fmul float %3104, 0x3F847AE140000000
  %3108 = fmul float %3105, 0x3F847AE140000000
  %3109 = fmul float %3106, 0x3F847AE140000000
  %3110 = call float @dx.op.unary.f32(i32 23, float %3107), !dx.precise !29
  %3111 = call float @dx.op.unary.f32(i32 23, float %3108), !dx.precise !29
  %3112 = call float @dx.op.unary.f32(i32 23, float %3109), !dx.precise !29
  %3113 = fmul float %3110, 0x3FC4640000000000
  %3114 = fmul float %3111, 0x3FC4640000000000
  %3115 = fmul float %3112, 0x3FC4640000000000
  %3116 = call float @dx.op.unary.f32(i32 21, float %3113), !dx.precise !29
  %3117 = call float @dx.op.unary.f32(i32 21, float %3114), !dx.precise !29
  %3118 = call float @dx.op.unary.f32(i32 21, float %3115), !dx.precise !29
  %3119 = fmul float %3116, 0x4032DA0000000000
  %3120 = fmul float %3117, 0x4032DA0000000000
  %3121 = fmul float %3118, 0x4032DA0000000000
  %3122 = fadd float %3119, 8.359375e-01
  %3123 = fadd float %3120, 8.359375e-01
  %3124 = fadd float %3121, 8.359375e-01
  %3125 = fmul float %3116, 1.868750e+01
  %3126 = fmul float %3117, 1.868750e+01
  %3127 = fmul float %3118, 1.868750e+01
  %3128 = fadd float %3125, 1.000000e+00
  %3129 = fadd float %3126, 1.000000e+00
  %3130 = fadd float %3127, 1.000000e+00
  %3131 = fdiv float %3122, %3128
  %3132 = fdiv float %3123, %3129
  %3133 = fdiv float %3124, %3130
  %3134 = call float @dx.op.unary.f32(i32 23, float %3131), !dx.precise !29
  %3135 = call float @dx.op.unary.f32(i32 23, float %3132), !dx.precise !29
  %3136 = call float @dx.op.unary.f32(i32 23, float %3133), !dx.precise !29
  %3137 = fmul float %3134, 7.884375e+01
  %3138 = fmul float %3135, 7.884375e+01
  %3139 = fmul float %3136, 7.884375e+01
  %3140 = call float @dx.op.unary.f32(i32 21, float %3137), !dx.precise !29
  %3141 = call float @dx.op.unary.f32(i32 21, float %3138), !dx.precise !29
  %3142 = call float @dx.op.unary.f32(i32 21, float %3139), !dx.precise !29
  %3143 = fmul float %3140, 0x3FF9D1B6E0000000
  %3144 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A965080000000, float %3141, float %3143), !dx.precise !29
  %3145 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5AEA60000000, float %3142, float %3144), !dx.precise !29
  %3146 = fmul float %3140, 0x40118322E0000000
  %3147 = call float @dx.op.tertiary.f32(i32 46, float 0xC010FB6EE0000000, float %3141, float %3146), !dx.precise !29
  %3148 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0F68000000000, float %3142, float %3147), !dx.precise !29
  br label %3326
; <label>:3149
  %3150 = fcmp oeq float %2748, 2.000000e+00
  br i1 %3150, label %3151, label %3232
; <label>:3151
  %3152 = fmul float %3024, 0x3FDA649C60000000
  %3153 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD6E2A960000000, float %3025, float %3152), !dx.precise !29
  %3154 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC719FEA0000000, float %3026, float %3153), !dx.precise !29
  %3155 = fmul float %3024, 0x3FCB37C140000000
  %3156 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6E2A960000000, float %3025, float %3155), !dx.precise !29
  %3157 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB27B3220000000, float %3026, float %3156), !dx.precise !29
  %3158 = fmul float %3024, 0x3F93CB7540000000
  %3159 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBE838CA0000000, float %3025, float %3158), !dx.precise !29
  %3160 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEE6AC260000000, float %3026, float %3159), !dx.precise !29
  %3161 = fadd float %3154, %3157
  %3162 = fadd float %3161, %3160
  %3163 = fdiv float %3154, %3162
  %3164 = fdiv float %3157, %3162
  %3165 = fcmp oeq float %3157, 0.000000e+00
  br i1 %3165, label %3190, label %3166
; <label>:3166
  %3167 = fmul float %3163, 0xBFE9160B80000000
  %3168 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD1C2C5E0000000, float %3164, float %3167), !dx.precise !29
  %3169 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC3B0EAC0000000, float 1.000000e+00, float %3168), !dx.precise !29
  %3170 = fmul float %3163, 0x3FE7D947E0000000
  %3171 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCA49C1A0000000, float %3164, float %3170), !dx.precise !29
  %3172 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC52E6540000000, float 1.000000e+00, float %3171), !dx.precise !29
  %3173 = fmul float %3163, 0x3FD465B340000000
  %3174 = call float @dx.op.tertiary.f32(i32 46, float 0x400156E920000000, float %3164, float %3173), !dx.precise !29
  %3175 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD2A4FF00000000, float 1.000000e+00, float %3174), !dx.precise !29
  %3176 = fdiv float %3169, %3175
  %3177 = fdiv float %3172, %3175
  %3178 = fmul float %3176, 0x3FF65851A0000000
  %3179 = fmul float %3177, 0x3FF738EA60000000
  %3180 = call float @dx.op.unary.f32(i32 6, float %3176), !dx.precise !29
  %3181 = call float @dx.op.unary.f32(i32 6, float %3177), !dx.precise !29
  %3182 = fadd float %3180, 0x3FF7DFF160000000
  %3183 = fadd float %3181, 0x3FF865EF40000000
  %3184 = fdiv float %3178, %3182
  %3185 = fdiv float %3179, %3183
  %3186 = fmul float %3184, 0xBFF1FFEF20000000
  %3187 = call float @dx.op.tertiary.f32(i32 46, float 0xBFEF601F60000000, float %3185, float %3186), !dx.precise !29
  %3188 = fmul float %3184, 0x3FFDCFCDA0000000
  %3189 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFF8CB5E0000000, float %3185, float %3188), !dx.precise !29
  br label %3190
; <label>:3190
  %3191 = phi float [ %3187, %3166 ], [ 0.000000e+00, %3151 ]
  %3192 = phi float [ %3189, %3166 ], [ 0.000000e+00, %3151 ]
  %3193 = phi float [ %3157, %3166 ], [ 0.000000e+00, %3151 ]
  %3194 = fmul float %1873, 0x3FDA649C60000000
  %3195 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD6E2A960000000, float %1874, float %3194), !dx.precise !29
  %3196 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC719FEA0000000, float %1875, float %3195), !dx.precise !29
  %3197 = fmul float %1873, 0x3FCB37C140000000
  %3198 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6E2A960000000, float %1874, float %3197), !dx.precise !29
  %3199 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB27B3220000000, float %1875, float %3198), !dx.precise !29
  %3200 = fmul float %1873, 0x3F93CB7540000000
  %3201 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBE838CA0000000, float %1874, float %3200), !dx.precise !29
  %3202 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEE6AC260000000, float %1875, float %3201), !dx.precise !29
  %3203 = fadd float %3196, %3199
  %3204 = fadd float %3203, %3202
  %3205 = fdiv float %3196, %3204
  %3206 = fdiv float %3199, %3204
  %3207 = fcmp oeq float %3199, 0.000000e+00
  br i1 %3207, label %3326, label %3208
; <label>:3208
  %3209 = fmul float %3205, 0xBFE9160B80000000
  %3210 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD1C2C5E0000000, float %3206, float %3209), !dx.precise !29
  %3211 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC3B0EAC0000000, float 1.000000e+00, float %3210), !dx.precise !29
  %3212 = fmul float %3205, 0x3FE7D947E0000000
  %3213 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCA49C1A0000000, float %3206, float %3212), !dx.precise !29
  %3214 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC52E6540000000, float 1.000000e+00, float %3213), !dx.precise !29
  %3215 = fmul float %3205, 0x3FD465B340000000
  %3216 = call float @dx.op.tertiary.f32(i32 46, float 0x400156E920000000, float %3206, float %3215), !dx.precise !29
  %3217 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD2A4FF00000000, float 1.000000e+00, float %3216), !dx.precise !29
  %3218 = fdiv float %3211, %3217
  %3219 = fdiv float %3214, %3217
  %3220 = fmul float %3218, 0x3FF65851A0000000
  %3221 = fmul float %3219, 0x3FF738EA60000000
  %3222 = call float @dx.op.unary.f32(i32 6, float %3218), !dx.precise !29
  %3223 = call float @dx.op.unary.f32(i32 6, float %3219), !dx.precise !29
  %3224 = fadd float %3222, 0x3FF7DFF160000000
  %3225 = fadd float %3223, 0x3FF865EF40000000
  %3226 = fdiv float %3220, %3224
  %3227 = fdiv float %3221, %3225
  %3228 = fmul float %3226, 0xBFF1FFEF20000000
  %3229 = call float @dx.op.tertiary.f32(i32 46, float 0xBFEF601F60000000, float %3227, float %3228), !dx.precise !29
  %3230 = fmul float %3226, 0x3FFDCFCDA0000000
  %3231 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFF8CB5E0000000, float %3227, float %3230), !dx.precise !29
  br label %3326
; <label>:3232
  %3233 = fmul float %3024, 0x3FDA61D620000000
  %3234 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE129A2E0000000, float %3025, float %3233), !dx.precise !29
  %3235 = call float @dx.op.tertiary.f32(i32 46, float 0x3FAA572120000000, float %3026, float %3234), !dx.precise !29
  %3236 = fmul float %3024, 0x3FCB1FA760000000
  %3237 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE5C84A60000000, float %3025, float %3236), !dx.precise !29
  %3238 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBB7E5E00000000, float %3026, float %3237), !dx.precise !29
  %3239 = fmul float %3024, 0x3FB69AFD80000000
  %3240 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD207AE80000000, float %3025, float %3239), !dx.precise !29
  %3241 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE428C920000000, float %3026, float %3240), !dx.precise !29
  %3242 = call float @dx.op.unary.f32(i32 6, float %3235), !dx.precise !29
  %3243 = call float @dx.op.unary.f32(i32 6, float %3238), !dx.precise !29
  %3244 = call float @dx.op.unary.f32(i32 6, float %3241), !dx.precise !29
  %3245 = call float @dx.op.unary.f32(i32 23, float %3242), !dx.precise !29
  %3246 = call float @dx.op.unary.f32(i32 23, float %3243), !dx.precise !29
  %3247 = call float @dx.op.unary.f32(i32 23, float %3244), !dx.precise !29
  %3248 = fmul float %3245, 0x3FD5555560000000
  %3249 = fmul float %3246, 0x3FD5555560000000
  %3250 = fmul float %3247, 0x3FD5555560000000
  %3251 = call float @dx.op.unary.f32(i32 21, float %3248), !dx.precise !29
  %3252 = call float @dx.op.unary.f32(i32 21, float %3249), !dx.precise !29
  %3253 = call float @dx.op.unary.f32(i32 21, float %3250), !dx.precise !29
  %3254 = bitcast float %3235 to i32
  %3255 = bitcast float %3238 to i32
  %3256 = bitcast float %3241 to i32
  %3257 = and i32 %3254, -2147483648
  %3258 = and i32 %3255, -2147483648
  %3259 = and i32 %3256, -2147483648
  %3260 = bitcast float %3251 to i32
  %3261 = bitcast float %3252 to i32
  %3262 = bitcast float %3253 to i32
  %3263 = and i32 %3260, 2147483647
  %3264 = and i32 %3261, 2147483647
  %3265 = and i32 %3262, 2147483647
  %3266 = or i32 %3263, %3257
  %3267 = or i32 %3264, %3258
  %3268 = or i32 %3265, %3259
  %3269 = bitcast i32 %3266 to float
  %3270 = bitcast i32 %3267 to float
  %3271 = bitcast i32 %3268 to float
  %3272 = fmul float %3269, 0x3FCAF02A40000000
  %3273 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9655120000000, float %3270, float %3272), !dx.precise !29
  %3274 = call float @dx.op.tertiary.f32(i32 46, float 0xBF70ADD9C0000000, float %3271, float %3273), !dx.precise !29
  %3275 = fmul float %3269, 0x3FFFA5E1C0000000
  %3276 = call float @dx.op.tertiary.f32(i32 46, float 0xC0036DC1C0000000, float %3270, float %3275), !dx.precise !29
  %3277 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDCD68700000000, float %3271, float %3276), !dx.precise !29
  %3278 = fmul float %3269, 0x3F9A869680000000
  %3279 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE90C7760000000, float %3270, float %3278), !dx.precise !29
  %3280 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE9E0AC00000000, float %3271, float %3279), !dx.precise !29
  %3281 = fmul float %1873, 0x3FDA61D620000000
  %3282 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE129A2E0000000, float %1874, float %3281), !dx.precise !29
  %3283 = call float @dx.op.tertiary.f32(i32 46, float 0x3FAA572120000000, float %1875, float %3282), !dx.precise !29
  %3284 = fmul float %1873, 0x3FCB1FA760000000
  %3285 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE5C84A60000000, float %1874, float %3284), !dx.precise !29
  %3286 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBB7E5E00000000, float %1875, float %3285), !dx.precise !29
  %3287 = fmul float %1873, 0x3FB69AFD80000000
  %3288 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD207AE80000000, float %1874, float %3287), !dx.precise !29
  %3289 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE428C920000000, float %1875, float %3288), !dx.precise !29
  %3290 = call float @dx.op.unary.f32(i32 6, float %3283), !dx.precise !29
  %3291 = call float @dx.op.unary.f32(i32 6, float %3286), !dx.precise !29
  %3292 = call float @dx.op.unary.f32(i32 6, float %3289), !dx.precise !29
  %3293 = call float @dx.op.unary.f32(i32 23, float %3290), !dx.precise !29
  %3294 = call float @dx.op.unary.f32(i32 23, float %3291), !dx.precise !29
  %3295 = call float @dx.op.unary.f32(i32 23, float %3292), !dx.precise !29
  %3296 = fmul float %3293, 0x3FD5555560000000
  %3297 = fmul float %3294, 0x3FD5555560000000
  %3298 = fmul float %3295, 0x3FD5555560000000
  %3299 = call float @dx.op.unary.f32(i32 21, float %3296), !dx.precise !29
  %3300 = call float @dx.op.unary.f32(i32 21, float %3297), !dx.precise !29
  %3301 = call float @dx.op.unary.f32(i32 21, float %3298), !dx.precise !29
  %3302 = bitcast float %3283 to i32
  %3303 = bitcast float %3286 to i32
  %3304 = bitcast float %3289 to i32
  %3305 = and i32 %3302, -2147483648
  %3306 = and i32 %3303, -2147483648
  %3307 = and i32 %3304, -2147483648
  %3308 = bitcast float %3299 to i32
  %3309 = bitcast float %3300 to i32
  %3310 = bitcast float %3301 to i32
  %3311 = and i32 %3308, 2147483647
  %3312 = and i32 %3309, 2147483647
  %3313 = and i32 %3310, 2147483647
  %3314 = or i32 %3311, %3305
  %3315 = or i32 %3312, %3306
  %3316 = or i32 %3313, %3307
  %3317 = bitcast i32 %3314 to float
  %3318 = bitcast i32 %3315 to float
  %3319 = bitcast i32 %3316 to float
  %3320 = fmul float %3317, 0x3FFFA5E1C0000000
  %3321 = call float @dx.op.tertiary.f32(i32 46, float 0xC0036DC1C0000000, float %3318, float %3320), !dx.precise !29
  %3322 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDCD68700000000, float %3319, float %3321), !dx.precise !29
  %3323 = fmul float %3317, 0x3F9A869680000000
  %3324 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE90C7760000000, float %3318, float %3323), !dx.precise !29
  %3325 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE9E0AC00000000, float %3319, float %3324), !dx.precise !29
  br label %3326
; <label>:3326
  %3327 = phi float [ %3088, %3037 ], [ %3274, %3232 ], [ %3193, %3190 ], [ %3193, %3208 ]
  %3328 = phi float [ %3091, %3037 ], [ %3277, %3232 ], [ %3191, %3190 ], [ %3191, %3208 ]
  %3329 = phi float [ %3094, %3037 ], [ %3280, %3232 ], [ %3192, %3190 ], [ %3192, %3208 ]
  %3330 = phi float [ %3145, %3037 ], [ %3322, %3232 ], [ 0.000000e+00, %3190 ], [ %3229, %3208 ]
  %3331 = phi float [ %3148, %3037 ], [ %3325, %3232 ], [ 0.000000e+00, %3190 ], [ %3231, %3208 ]
  %3332 = fmul float %3328, %3328
  %3333 = fmul float %3329, %3329
  %3334 = fadd float %3332, %3333
  %3335 = call float @dx.op.unary.f32(i32 24, float %3334), !dx.precise !29
  %3336 = fsub float %3330, %3328
  %3337 = fsub float %3331, %3329
  %3338 = fmul float %2750, %3336
  %3339 = fmul float %2750, %3337
  %3340 = fadd float %3328, %3338
  %3341 = fadd float %3329, %3339
  %3342 = fmul float %3340, %3340
  %3343 = fmul float %3341, %3341
  %3344 = fadd float %3342, %3343
  %3345 = call float @dx.op.unary.f32(i32 24, float %3344), !dx.precise !29
  %3346 = fdiv float %3335, %3345
  %3347 = fcmp oeq float %3345, 0.000000e+00
  %3348 = select i1 %3347, float 1.000000e+00, float %3346
  %3349 = fmul float %3340, %3348
  %3350 = fmul float %3341, %3348
  br label %3500
; <label>:3351
  br i1 %3035, label %3352, label %3410, !dx.controlflow.hints !38
; <label>:3352
  %3353 = fmul float %3024, 0x3FD3600E20000000
  %3354 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE39373E0000000, float %3025, float %3353), !dx.precise !29
  %3355 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB7218700000000, float %3026, float %3354), !dx.precise !29
  %3356 = fmul float %3024, 0x3FC4BF3BC0000000
  %3357 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6D85BC0000000, float %3025, float %3356), !dx.precise !29
  %3358 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBFAB49E0000000, float %3026, float %3357), !dx.precise !29
  %3359 = fmul float %3024, 0x3FA41D4100000000
  %3360 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC1EE7100000000, float %3025, float %3359), !dx.precise !29
  %3361 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9FDD780000000, float %3026, float %3360), !dx.precise !29
  %3362 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3355), !dx.precise !29
  %3363 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3358), !dx.precise !29
  %3364 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3361), !dx.precise !29
  %3365 = fmul float %3362, 0x3F847AE140000000
  %3366 = fmul float %3363, 0x3F847AE140000000
  %3367 = fmul float %3364, 0x3F847AE140000000
  %3368 = call float @dx.op.unary.f32(i32 23, float %3365), !dx.precise !29
  %3369 = call float @dx.op.unary.f32(i32 23, float %3366), !dx.precise !29
  %3370 = call float @dx.op.unary.f32(i32 23, float %3367), !dx.precise !29
  %3371 = fmul float %3368, 0x3FC4640000000000
  %3372 = fmul float %3369, 0x3FC4640000000000
  %3373 = fmul float %3370, 0x3FC4640000000000
  %3374 = call float @dx.op.unary.f32(i32 21, float %3371), !dx.precise !29
  %3375 = call float @dx.op.unary.f32(i32 21, float %3372), !dx.precise !29
  %3376 = call float @dx.op.unary.f32(i32 21, float %3373), !dx.precise !29
  %3377 = fmul float %3374, 0x4032DA0000000000
  %3378 = fmul float %3375, 0x4032DA0000000000
  %3379 = fmul float %3376, 0x4032DA0000000000
  %3380 = fadd float %3377, 8.359375e-01
  %3381 = fadd float %3378, 8.359375e-01
  %3382 = fadd float %3379, 8.359375e-01
  %3383 = fmul float %3374, 1.868750e+01
  %3384 = fmul float %3375, 1.868750e+01
  %3385 = fmul float %3376, 1.868750e+01
  %3386 = fadd float %3383, 1.000000e+00
  %3387 = fadd float %3384, 1.000000e+00
  %3388 = fadd float %3385, 1.000000e+00
  %3389 = fdiv float %3380, %3386
  %3390 = fdiv float %3381, %3387
  %3391 = fdiv float %3382, %3388
  %3392 = call float @dx.op.unary.f32(i32 23, float %3389), !dx.precise !29
  %3393 = call float @dx.op.unary.f32(i32 23, float %3390), !dx.precise !29
  %3394 = call float @dx.op.unary.f32(i32 23, float %3391), !dx.precise !29
  %3395 = fmul float %3392, 7.884375e+01
  %3396 = fmul float %3393, 7.884375e+01
  %3397 = fmul float %3394, 7.884375e+01
  %3398 = call float @dx.op.unary.f32(i32 21, float %3395), !dx.precise !29
  %3399 = call float @dx.op.unary.f32(i32 21, float %3396), !dx.precise !29
  %3400 = call float @dx.op.unary.f32(i32 21, float %3397), !dx.precise !29
  %3401 = fmul float %3398, 5.000000e-01
  %3402 = call float @dx.op.tertiary.f32(i32 46, float 5.000000e-01, float %3399, float %3401), !dx.precise !29
  %3403 = call float @dx.op.tertiary.f32(i32 46, float 0.000000e+00, float %3400, float %3402), !dx.precise !29
  %3404 = fmul float %3398, 0x3FF9D1B6E0000000
  %3405 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A965080000000, float %3399, float %3404), !dx.precise !29
  %3406 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5AEA60000000, float %3400, float %3405), !dx.precise !29
  %3407 = fmul float %3398, 0x40118322E0000000
  %3408 = call float @dx.op.tertiary.f32(i32 46, float 0xC010FB6EE0000000, float %3399, float %3407), !dx.precise !29
  %3409 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC0F68000000000, float %3400, float %3408), !dx.precise !29
  br label %3500
; <label>:3410
  %3411 = fcmp oeq float %2748, 2.000000e+00
  br i1 %3411, label %3412, label %3451
; <label>:3412
  %3413 = fmul float %3024, 0x3FDA649C60000000
  %3414 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD6E2A960000000, float %3025, float %3413), !dx.precise !29
  %3415 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC719FEA0000000, float %3026, float %3414), !dx.precise !29
  %3416 = fmul float %3024, 0x3FCB37C140000000
  %3417 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE6E2A960000000, float %3025, float %3416), !dx.precise !29
  %3418 = call float @dx.op.tertiary.f32(i32 46, float 0x3FB27B3220000000, float %3026, float %3417), !dx.precise !29
  %3419 = fmul float %3024, 0x3F93CB7540000000
  %3420 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBE838CA0000000, float %3025, float %3419), !dx.precise !29
  %3421 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEE6AC260000000, float %3026, float %3420), !dx.precise !29
  %3422 = fadd float %3415, %3418
  %3423 = fadd float %3422, %3421
  %3424 = fdiv float %3415, %3423
  %3425 = fdiv float %3418, %3423
  %3426 = fcmp oeq float %3418, 0.000000e+00
  br i1 %3426, label %3500, label %3427
; <label>:3427
  %3428 = fmul float %3424, 0xBFE9160B80000000
  %3429 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD1C2C5E0000000, float %3425, float %3428), !dx.precise !29
  %3430 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC3B0EAC0000000, float 1.000000e+00, float %3429), !dx.precise !29
  %3431 = fmul float %3424, 0x3FE7D947E0000000
  %3432 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCA49C1A0000000, float %3425, float %3431), !dx.precise !29
  %3433 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC52E6540000000, float 1.000000e+00, float %3432), !dx.precise !29
  %3434 = fmul float %3424, 0x3FD465B340000000
  %3435 = call float @dx.op.tertiary.f32(i32 46, float 0x400156E920000000, float %3425, float %3434), !dx.precise !29
  %3436 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD2A4FF00000000, float 1.000000e+00, float %3435), !dx.precise !29
  %3437 = fdiv float %3430, %3436
  %3438 = fdiv float %3433, %3436
  %3439 = fmul float %3437, 0x3FF65851A0000000
  %3440 = fmul float %3438, 0x3FF738EA60000000
  %3441 = call float @dx.op.unary.f32(i32 6, float %3437), !dx.precise !29
  %3442 = call float @dx.op.unary.f32(i32 6, float %3438), !dx.precise !29
  %3443 = fadd float %3441, 0x3FF7DFF160000000
  %3444 = fadd float %3442, 0x3FF865EF40000000
  %3445 = fdiv float %3439, %3443
  %3446 = fdiv float %3440, %3444
  %3447 = fmul float %3445, 0xBFF1FFEF20000000
  %3448 = call float @dx.op.tertiary.f32(i32 46, float 0xBFEF601F60000000, float %3446, float %3447), !dx.precise !29
  %3449 = fmul float %3445, 0x3FFDCFCDA0000000
  %3450 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFF8CB5E0000000, float %3446, float %3449), !dx.precise !29
  br label %3500
; <label>:3451
  %3452 = fmul float %3024, 0x3FDA61D620000000
  %3453 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE129A2E0000000, float %3025, float %3452), !dx.precise !29
  %3454 = call float @dx.op.tertiary.f32(i32 46, float 0x3FAA572120000000, float %3026, float %3453), !dx.precise !29
  %3455 = fmul float %3024, 0x3FCB1FA760000000
  %3456 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE5C84A60000000, float %3025, float %3455), !dx.precise !29
  %3457 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBB7E5E00000000, float %3026, float %3456), !dx.precise !29
  %3458 = fmul float %3024, 0x3FB69AFD80000000
  %3459 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD207AE80000000, float %3025, float %3458), !dx.precise !29
  %3460 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE428C920000000, float %3026, float %3459), !dx.precise !29
  %3461 = call float @dx.op.unary.f32(i32 6, float %3454), !dx.precise !29
  %3462 = call float @dx.op.unary.f32(i32 6, float %3457), !dx.precise !29
  %3463 = call float @dx.op.unary.f32(i32 6, float %3460), !dx.precise !29
  %3464 = call float @dx.op.unary.f32(i32 23, float %3461), !dx.precise !29
  %3465 = call float @dx.op.unary.f32(i32 23, float %3462), !dx.precise !29
  %3466 = call float @dx.op.unary.f32(i32 23, float %3463), !dx.precise !29
  %3467 = fmul float %3464, 0x3FD5555560000000
  %3468 = fmul float %3465, 0x3FD5555560000000
  %3469 = fmul float %3466, 0x3FD5555560000000
  %3470 = call float @dx.op.unary.f32(i32 21, float %3467), !dx.precise !29
  %3471 = call float @dx.op.unary.f32(i32 21, float %3468), !dx.precise !29
  %3472 = call float @dx.op.unary.f32(i32 21, float %3469), !dx.precise !29
  %3473 = bitcast float %3454 to i32
  %3474 = bitcast float %3457 to i32
  %3475 = bitcast float %3460 to i32
  %3476 = and i32 %3473, -2147483648
  %3477 = and i32 %3474, -2147483648
  %3478 = and i32 %3475, -2147483648
  %3479 = bitcast float %3470 to i32
  %3480 = bitcast float %3471 to i32
  %3481 = bitcast float %3472 to i32
  %3482 = and i32 %3479, 2147483647
  %3483 = and i32 %3480, 2147483647
  %3484 = and i32 %3481, 2147483647
  %3485 = or i32 %3482, %3476
  %3486 = or i32 %3483, %3477
  %3487 = or i32 %3484, %3478
  %3488 = bitcast i32 %3485 to float
  %3489 = bitcast i32 %3486 to float
  %3490 = bitcast i32 %3487 to float
  %3491 = fmul float %3488, 0x3FCAF02A40000000
  %3492 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE9655120000000, float %3489, float %3491), !dx.precise !29
  %3493 = call float @dx.op.tertiary.f32(i32 46, float 0xBF70ADD9C0000000, float %3490, float %3492), !dx.precise !29
  %3494 = fmul float %3488, 0x3FFFA5E1C0000000
  %3495 = call float @dx.op.tertiary.f32(i32 46, float 0xC0036DC1C0000000, float %3489, float %3494), !dx.precise !29
  %3496 = call float @dx.op.tertiary.f32(i32 46, float 0x3FDCD68700000000, float %3490, float %3495), !dx.precise !29
  %3497 = fmul float %3488, 0x3F9A869680000000
  %3498 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE90C7760000000, float %3489, float %3497), !dx.precise !29
  %3499 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE9E0AC00000000, float %3490, float %3498), !dx.precise !29
  br label %3500
; <label>:3500
  %3501 = phi float [ %3327, %3326 ], [ %3403, %3352 ], [ %3493, %3451 ], [ %3418, %3427 ], [ 0.000000e+00, %3412 ]
  %3502 = phi float [ %3349, %3326 ], [ %3406, %3352 ], [ %3496, %3451 ], [ %3448, %3427 ], [ 0.000000e+00, %3412 ]
  %3503 = phi float [ %3350, %3326 ], [ %3409, %3352 ], [ %3499, %3451 ], [ %3450, %3427 ], [ 0.000000e+00, %3412 ]
  br i1 %3027, label %3504, label %3514
; <label>:3504
  %3505 = fsub float 1.000000e+00, %2738
  %3506 = fdiv float %2783, 1.000000e+02
  %3507 = call float @dx.op.unary.f32(i32 23, float %3506), !dx.precise !29
  %3508 = fmul float %3505, %3507
  %3509 = call float @dx.op.unary.f32(i32 21, float %3508), !dx.precise !29
  %3510 = call float @dx.op.unary.f32(i32 7, float %3509), !dx.precise !29
  %3511 = fsub float 1.000000e+00, %3510
  %3512 = fmul float %3502, %3511
  %3513 = fmul float %3503, %3511
  br label %3514
; <label>:3514
  %3515 = phi float [ %3512, %3504 ], [ %3502, %3500 ]
  %3516 = phi float [ %3513, %3504 ], [ %3503, %3500 ]
  br i1 %3032, label %3517, label %3532
; <label>:3517
  %3518 = fmul float %2783, 1.000000e+02
  %3519 = fdiv float %3518, 1.000000e+04
  %3520 = call float @dx.op.unary.f32(i32 7, float %3519), !dx.precise !29
  %3521 = call float @dx.op.unary.f32(i32 6, float %2737), !dx.precise !29
  %3522 = fmul float %3521, 1.000000e+02
  %3523 = fsub float 1.000000e+00, %3520
  %3524 = call float @dx.op.unary.f32(i32 23, float %3523), !dx.precise !29
  %3525 = fmul float %3524, %3522
  %3526 = call float @dx.op.unary.f32(i32 21, float %3525), !dx.precise !29
  %3527 = fcmp ogt float %2736, -0.000000e+00
  %3528 = fsub float 2.000000e+00, %3526
  %3529 = select i1 %3527, float %3528, float %3526
  %3530 = fmul float %3515, %3529
  %3531 = fmul float %3516, %3529
  br label %3532
; <label>:3532
  %3533 = phi float [ %3530, %3517 ], [ %3515, %3514 ]
  %3534 = phi float [ %3531, %3517 ], [ %3516, %3514 ]
  %3535 = fmul float %2734, %3533
  %3536 = fmul float %2734, %3534
  br i1 %3035, label %3537, label %3591, !dx.controlflow.hints !39
; <label>:3537
  %3538 = fmul float %3501, 0x3FEFFFFFE0000000
  %3539 = call float @dx.op.tertiary.f32(i32 46, float 0x3F81A044E0000000, float %3535, float %3538), !dx.precise !29
  %3540 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC6CB180000000, float %3536, float %3539), !dx.precise !29
  %3541 = call float @dx.op.tertiary.f32(i32 46, float 0xBF81A044E0000000, float %3535, float %3538), !dx.precise !29
  %3542 = call float @dx.op.tertiary.f32(i32 46, float 0xBFBC6CB180000000, float %3536, float %3541), !dx.precise !29
  %3543 = fmul float %3501, 0x3FEFFFFF80000000
  %3544 = call float @dx.op.tertiary.f32(i32 46, float 0x3FE1EBE640000000, float %3535, float %3543), !dx.precise !29
  %3545 = call float @dx.op.tertiary.f32(i32 46, float 0xBFD4853BA0000000, float %3536, float %3544), !dx.precise !29
  %3546 = call float @dx.op.unary.f32(i32 23, float %3540), !dx.precise !29
  %3547 = call float @dx.op.unary.f32(i32 23, float %3542), !dx.precise !29
  %3548 = call float @dx.op.unary.f32(i32 23, float %3545), !dx.precise !29
  %3549 = fmul float %3546, 0x3F89F9B580000000
  %3550 = fmul float %3547, 0x3F89F9B580000000
  %3551 = fmul float %3548, 0x3F89F9B580000000
  %3552 = call float @dx.op.unary.f32(i32 21, float %3549), !dx.precise !29
  %3553 = call float @dx.op.unary.f32(i32 21, float %3550), !dx.precise !29
  %3554 = call float @dx.op.unary.f32(i32 21, float %3551), !dx.precise !29
  %3555 = fadd float %3552, -8.359375e-01
  %3556 = fadd float %3553, -8.359375e-01
  %3557 = fadd float %3554, -8.359375e-01
  %3558 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3555), !dx.precise !29
  %3559 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3556), !dx.precise !29
  %3560 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3557), !dx.precise !29
  %3561 = fmul float %3552, 1.868750e+01
  %3562 = fmul float %3553, 1.868750e+01
  %3563 = fmul float %3554, 1.868750e+01
  %3564 = fsub float 0x4032DA0000000000, %3561
  %3565 = fsub float 0x4032DA0000000000, %3562
  %3566 = fsub float 0x4032DA0000000000, %3563
  %3567 = fdiv float %3558, %3564
  %3568 = fdiv float %3559, %3565
  %3569 = fdiv float %3560, %3566
  %3570 = call float @dx.op.unary.f32(i32 23, float %3567), !dx.precise !29
  %3571 = call float @dx.op.unary.f32(i32 23, float %3568), !dx.precise !29
  %3572 = call float @dx.op.unary.f32(i32 23, float %3569), !dx.precise !29
  %3573 = fmul float %3570, 0x40191C0D60000000
  %3574 = fmul float %3571, 0x40191C0D60000000
  %3575 = fmul float %3572, 0x40191C0D60000000
  %3576 = call float @dx.op.unary.f32(i32 21, float %3573), !dx.precise !29
  %3577 = call float @dx.op.unary.f32(i32 21, float %3574), !dx.precise !29
  %3578 = call float @dx.op.unary.f32(i32 21, float %3575), !dx.precise !29
  %3579 = fmul float %3576, 1.000000e+02
  %3580 = fmul float %3577, 1.000000e+02
  %3581 = fmul float %3578, 1.000000e+02
  %3582 = fmul float %3579, 0x40186417E0000000
  %3583 = call float @dx.op.tertiary.f32(i32 46, float 0xC014FEE480000000, float %3580, float %3582), !dx.precise !29
  %3584 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBF00C000000000, float %3581, float %3583), !dx.precise !29
  %3585 = fmul float %3579, 0xBFF5FD8A00000000
  %3586 = call float @dx.op.tertiary.f32(i32 46, float 0x4005040660000000, float %3580, float %3585), !dx.precise !29
  %3587 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCFA47CA0000000, float %3581, float %3586), !dx.precise !29
  %3588 = fmul float %3579, 0xBFADA303C0000000
  %3589 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC97F9100000000, float %3580, float %3588), !dx.precise !29
  %3590 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF4498380000000, float %3581, float %3589), !dx.precise !29
  br label %3657
; <label>:3591
  %3592 = fcmp oeq float %2748, 2.000000e+00
  br i1 %3592, label %3593, label %3635
; <label>:3593
  %3594 = fmul float %3535, 0xC014266C40000000
  %3595 = call float @dx.op.tertiary.f32(i32 46, float 0xC00409F220000000, float %3536, float %3594), !dx.precise !29
  %3596 = fmul float %3535, 0x40130A4520000000
  %3597 = call float @dx.op.tertiary.f32(i32 46, float 0x4006FDFA80000000, float %3536, float %3596), !dx.precise !29
  %3598 = fmul float %3595, 0xBFF7DFF160000000
  %3599 = fmul float %3597, 0xBFF865EF40000000
  %3600 = call float @dx.op.unary.f32(i32 6, float %3595), !dx.precise !29
  %3601 = call float @dx.op.unary.f32(i32 6, float %3597), !dx.precise !29
  %3602 = fadd float %3600, 0xBFF65851A0000000
  %3603 = fadd float %3601, 0xBFF738EA60000000
  %3604 = fdiv float %3598, %3602
  %3605 = fdiv float %3599, %3603
  %3606 = fmul float %3604, 0x3FC565E000000000
  %3607 = call float @dx.op.tertiary.f32(i32 46, float 0x3FC2161CA0000000, float %3605, float %3606), !dx.precise !29
  %3608 = call float @dx.op.tertiary.f32(i32 46, float 0xBF806A5520000000, float 1.000000e+00, float %3607), !dx.precise !29
  %3609 = fmul float %3604, 0xBFC352A0A0000000
  %3610 = call float @dx.op.tertiary.f32(i32 46, float 0xBFC3DD1AA0000000, float %3605, float %3609), !dx.precise !29
  %3611 = call float @dx.op.tertiary.f32(i32 46, float 0xBF814562C0000000, float 1.000000e+00, float %3610), !dx.precise !29
  %3612 = fmul float %3604, 0x3FEE169120000000
  %3613 = call float @dx.op.tertiary.f32(i32 46, float 1.000000e+00, float %3605, float %3612), !dx.precise !29
  %3614 = call float @dx.op.tertiary.f32(i32 46, float 0xBF9A3F6E80000000, float 1.000000e+00, float %3613), !dx.precise !29
  %3615 = fdiv float %3608, %3614
  %3616 = fcmp oeq float %3614, 0.000000e+00
  %3617 = select i1 %3616, float 0.000000e+00, float %3615
  %3618 = fdiv float %3611, %3614
  %3619 = select i1 %3616, float 0.000000e+00, float %3618
  %3620 = fsub float 1.000000e+00, %3617
  %3621 = fsub float %3620, %3619
  %3622 = fdiv float %3617, %3619
  %3623 = fdiv float %3621, %3619
  %3624 = fmul float %3501, %3622
  %3625 = fmul float %3501, %3623
  %3626 = fmul float %3624, 0x4009ED81A0000000
  %3627 = call float @dx.op.tertiary.f32(i32 46, float 0xBFF8991F20000000, float %3501, float %3626), !dx.precise !29
  %3628 = call float @dx.op.tertiary.f32(i32 46, float 0xBFDFE93D20000000, float %3625, float %3627), !dx.precise !29
  %3629 = fmul float %3624, 0xBFEF040B40000000
  %3630 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFE03F680000000, float %3501, float %3629), !dx.precise !29
  %3631 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA546B460000000, float %3625, float %3630), !dx.precise !29
  %3632 = fmul float %3624, 0x3FAC7B8BC0000000
  %3633 = call float @dx.op.tertiary.f32(i32 46, float 0xBFCA1BEAC0000000, float %3501, float %3632), !dx.precise !29
  %3634 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E95B00000000, float %3625, float %3633), !dx.precise !29
  br label %3657
; <label>:3635
  %3636 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD95D9920000000, float %3535, float %3501), !dx.precise !29
  %3637 = call float @dx.op.tertiary.f32(i32 46, float 0x3FCB9F7520000000, float %3536, float %3636), !dx.precise !29
  %3638 = call float @dx.op.tertiary.f32(i32 46, float 0xBFBB061180000000, float %3535, float %3501), !dx.precise !29
  %3639 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB058BF40000000, float %3536, float %3638), !dx.precise !29
  %3640 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB6E86F60000000, float %3535, float %3501), !dx.precise !29
  %3641 = call float @dx.op.tertiary.f32(i32 46, float 0xBFF4A9ECC0000000, float %3536, float %3640), !dx.precise !29
  %3642 = fmul float %3637, %3637
  %3643 = fmul float %3639, %3639
  %3644 = fmul float %3641, %3641
  %3645 = fmul float %3637, %3642
  %3646 = fmul float %3639, %3643
  %3647 = fmul float %3641, %3644
  %3648 = fmul float %3645, 0x40104E9560000000
  %3649 = call float @dx.op.tertiary.f32(i32 46, float 0xC00A763180000000, float %3646, float %3648), !dx.precise !29
  %3650 = call float @dx.op.tertiary.f32(i32 46, float 0x3FCD906C40000000, float %3647, float %3649), !dx.precise !29
  %3651 = fmul float %3645, 0xBFF44B85A0000000
  %3652 = call float @dx.op.tertiary.f32(i32 46, float 0x4004E0C880000000, float %3646, float %3651), !dx.precise !29
  %3653 = call float @dx.op.tertiary.f32(i32 46, float 0xBFD5D82D40000000, float %3647, float %3652), !dx.precise !29
  %3654 = fmul float %3645, 0xBF712FEA60000000
  %3655 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE68267C0000000, float %3646, float %3654), !dx.precise !29
  %3656 = call float @dx.op.tertiary.f32(i32 46, float 0x3FFB5263C0000000, float %3647, float %3655), !dx.precise !29
  br label %3657
; <label>:3657
  %3658 = phi float [ %3584, %3537 ], [ %3628, %3593 ], [ %3650, %3635 ], [ %3024, %3023 ]
  %3659 = phi float [ %3587, %3537 ], [ %3631, %3593 ], [ %3653, %3635 ], [ %3025, %3023 ]
  %3660 = phi float [ %3590, %3537 ], [ %3634, %3593 ], [ %3656, %3635 ], [ %3026, %3023 ]
  %3661 = fmul float %3658, 0x3FE39E7E80000000
  %3662 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD5BABF40000000, float %3659, float %3661), !dx.precise !29
  %3663 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA8421EA0000000, float %3660, float %3662), !dx.precise !29
  %3664 = fmul float %3658, 0x3FB1F83740000000
  %3665 = call float @dx.op.tertiary.f32(i32 46, float 0x3FED52C560000000, float %3659, float %3664), !dx.precise !29
  %3666 = call float @dx.op.tertiary.f32(i32 46, float 0x3F8B8CEE60000000, float %3660, float %3665), !dx.precise !29
  %3667 = fmul float %3658, 0x3F951C4100000000
  %3668 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC0CC3C0000000, float %3659, float %3667), !dx.precise !29
  %3669 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEBD58580000000, float %3660, float %3668), !dx.precise !29
  %3670 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3663), !dx.precise !29
  %3671 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3666), !dx.precise !29
  %3672 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %3669), !dx.precise !29
  %3673 = fmul float %3670, 0x3FF069C740000000
  %3674 = call float @dx.op.tertiary.f32(i32 46, float 0xBF9488D2E0000000, float %3671, float %3673), !dx.precise !29
  %3675 = call float @dx.op.tertiary.f32(i32 46, float 0xBF77A3EA80000000, float %3672, float %3674), !dx.precise !29
  %3676 = fmul float %3670, 0xBF624DD000000000
  %3677 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF012C940000000, float %3671, float %3676), !dx.precise !29
  %3678 = call float @dx.op.tertiary.f32(i32 46, float 0xBF6344C780000000, float %3672, float %3677), !dx.precise !29
  %3679 = fmul float %3670, 0xBF7488E140000000
  %3680 = call float @dx.op.tertiary.f32(i32 46, float 0xBF99E5A400000000, float %3671, float %3679), !dx.precise !29
  %3681 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF07C1F80000000, float %3672, float %3680), !dx.precise !29
  %3682 = call float @dx.op.binary.f32(i32 36, float %3675, float %2782), !dx.precise !29
  %3683 = call float @dx.op.binary.f32(i32 36, float %3678, float %2782), !dx.precise !29
  %3684 = call float @dx.op.binary.f32(i32 36, float %3681, float %2782), !dx.precise !29
  %3685 = fmul float %3682, 0x3FFA915F00000000
  %3686 = call float @dx.op.tertiary.f32(i32 46, float 0xBFE2CDF4C0000000, float %3683, float %3685), !dx.precise !29
  %3687 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB2A64B00000000, float %3684, float %3686), !dx.precise !29
  %3688 = fmul float %3682, 0xBFBFE28B00000000
  %3689 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF2205BA0000000, float %3683, float %3688), !dx.precise !29
  %3690 = call float @dx.op.tertiary.f32(i32 46, float 0xBF81198080000000, float %3684, float %3689), !dx.precise !29
  %3691 = fmul float %3682, 0xBF92961CC0000000
  %3692 = call float @dx.op.tertiary.f32(i32 46, float 0xBFB9BF89C0000000, float %3683, float %3691), !dx.precise !29
  %3693 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF1E65140000000, float %3684, float %3692), !dx.precise !29
  br label %3694
; <label>:3694
  %3695 = phi float [ %2719, %2698 ], [ %3687, %3657 ]
  %3696 = phi float [ %2722, %2698 ], [ %3690, %3657 ]
  %3697 = phi float [ %2725, %2698 ], [ %3693, %3657 ]
  %3698 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 4)
  %3699 = extractvalue %dx.types.CBufRet.f32 %3698, 1
  %3700 = fcmp ogt float %3699, 5.000000e-01
  br i1 %3700, label %3701, label %3755
; <label>:3701
  %3702 = fcmp ogt float %3699, 1.500000e+00
  %3703 = select i1 %3702, float 0x4003333340000000, float 0x40019999A0000000
  %3704 = call float @dx.op.unary.f32(i32 6, float %3695), !dx.precise !29
  %3705 = call float @dx.op.unary.f32(i32 6, float %3696), !dx.precise !29
  %3706 = call float @dx.op.unary.f32(i32 6, float %3697), !dx.precise !29
  %3707 = call float @dx.op.unary.f32(i32 23, float %3704), !dx.precise !29
  %3708 = call float @dx.op.unary.f32(i32 23, float %3705), !dx.precise !29
  %3709 = call float @dx.op.unary.f32(i32 23, float %3706), !dx.precise !29
  %3710 = fmul float %3707, 0x3FDAAAAAA0000000
  %3711 = fmul float %3708, 0x3FDAAAAAA0000000
  %3712 = fmul float %3709, 0x3FDAAAAAA0000000
  %3713 = call float @dx.op.unary.f32(i32 21, float %3710), !dx.precise !29
  %3714 = call float @dx.op.unary.f32(i32 21, float %3711), !dx.precise !29
  %3715 = call float @dx.op.unary.f32(i32 21, float %3712), !dx.precise !29
  %3716 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E147A0000000, float %3713, float 0xBFAC28F5C0000000), !dx.precise !29
  %3717 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E147A0000000, float %3714, float 0xBFAC28F5C0000000), !dx.precise !29
  %3718 = call float @dx.op.tertiary.f32(i32 46, float 0x3FF0E147A0000000, float %3715, float 0xBFAC28F5C0000000), !dx.precise !29
  %3719 = fmul float %3704, 0x4029D70A40000000
  %3720 = fmul float %3705, 0x4029D70A40000000
  %3721 = fmul float %3706, 0x4029D70A40000000
  %3722 = fcmp ole float %3704, 0x3F69A5C380000000
  %3723 = fcmp ole float %3705, 0x3F69A5C380000000
  %3724 = fcmp ole float %3706, 0x3F69A5C380000000
  %3725 = select i1 %3722, float %3719, float %3716
  %3726 = select i1 %3723, float %3720, float %3717
  %3727 = select i1 %3724, float %3721, float %3718
  %3728 = call float @dx.op.unary.f32(i32 23, float %3725), !dx.precise !29
  %3729 = call float @dx.op.unary.f32(i32 23, float %3726), !dx.precise !29
  %3730 = call float @dx.op.unary.f32(i32 23, float %3727), !dx.precise !29
  %3731 = fmul float %3703, %3728
  %3732 = fmul float %3703, %3729
  %3733 = fmul float %3703, %3730
  %3734 = call float @dx.op.unary.f32(i32 21, float %3731), !dx.precise !29
  %3735 = call float @dx.op.unary.f32(i32 21, float %3732), !dx.precise !29
  %3736 = call float @dx.op.unary.f32(i32 21, float %3733), !dx.precise !29
  %3737 = bitcast float %3695 to i32
  %3738 = bitcast float %3696 to i32
  %3739 = bitcast float %3697 to i32
  %3740 = and i32 %3737, -2147483648
  %3741 = and i32 %3738, -2147483648
  %3742 = and i32 %3739, -2147483648
  %3743 = bitcast float %3734 to i32
  %3744 = bitcast float %3735 to i32
  %3745 = bitcast float %3736 to i32
  %3746 = and i32 %3743, 2147483647
  %3747 = and i32 %3744, 2147483647
  %3748 = and i32 %3745, 2147483647
  %3749 = or i32 %3746, %3740
  %3750 = or i32 %3747, %3741
  %3751 = or i32 %3748, %3742
  %3752 = bitcast i32 %3749 to float
  %3753 = bitcast i32 %3750 to float
  %3754 = bitcast i32 %3751 to float
  br label %3755
; <label>:3755
  %3756 = phi float [ %3752, %3701 ], [ %3695, %3694 ]
  %3757 = phi float [ %3753, %3701 ], [ %3696, %3694 ]
  %3758 = phi float [ %3754, %3701 ], [ %3697, %3694 ]
  %3759 = fmul float %3756, 0x3FE39E7E80000000
  %3760 = call float @dx.op.tertiary.f32(i32 46, float 0x3FD5BABF40000000, float %3757, float %3759), !dx.precise !29
  %3761 = call float @dx.op.tertiary.f32(i32 46, float 0x3FA8421EA0000000, float %3758, float %3760), !dx.precise !29
  %3762 = fmul float %3756, 0x3FB1F83740000000
  %3763 = call float @dx.op.tertiary.f32(i32 46, float 0x3FED52C560000000, float %3757, float %3762), !dx.precise !29
  %3764 = call float @dx.op.tertiary.f32(i32 46, float 0x3F8B8CEE60000000, float %3758, float %3763), !dx.precise !29
  %3765 = fmul float %3756, 0x3F951C4100000000
  %3766 = call float @dx.op.tertiary.f32(i32 46, float 0x3FBC0CC3C0000000, float %3757, float %3765), !dx.precise !29
  %3767 = call float @dx.op.tertiary.f32(i32 46, float 0x3FEBD58580000000, float %3758, float %3766), !dx.precise !29
  %3768 = call float @dx.op.binary.f32(i32 35, float %3761, float 0.000000e+00), !dx.precise !29
  %3769 = call float @dx.op.binary.f32(i32 35, float %3764, float 0.000000e+00), !dx.precise !29
  %3770 = call float @dx.op.binary.f32(i32 35, float %3767, float 0.000000e+00), !dx.precise !29
  %3771 = call float @dx.op.binary.f32(i32 36, float %3768, float %81), !dx.precise !29
  %3772 = call float @dx.op.binary.f32(i32 36, float %3769, float %81), !dx.precise !29
  %3773 = call float @dx.op.binary.f32(i32 36, float %3770, float %81), !dx.precise !29
  br label %3963
; <label>:3774
  %3775 = extractvalue %dx.types.CBufRet.f32 %19, 0
  %3776 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %3, i32 2)
  %3777 = extractvalue %dx.types.CBufRet.f32 %3776, 2
  %3778 = call float @dx.op.dot3.f32(i32 55, float %695, float %696, float %697, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %3779 = call float @dx.op.binary.f32(i32 35, float %3778, float 0.000000e+00), !dx.precise !29
  %3780 = call float @dx.op.binary.f32(i32 35, float %3779, float 0.000000e+00), !dx.precise !29
  %3781 = fmul float %81, 0x3FD6666660000000
  %3782 = call float @dx.op.binary.f32(i32 36, float %3781, float 1.000000e+00), !dx.precise !29
  %3783 = fcmp ugt float %3780, %3782
  br i1 %3783, label %3784, label %3803
; <label>:3784
  %3785 = fsub float %81, %3782
  %3786 = call float @dx.op.binary.f32(i32 35, float %3785, float 0x3F1A36E2E0000000), !dx.precise !29
  %3787 = fmul float %81, 2.500000e+00
  %3788 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %3787), !dx.precise !29
  %3789 = fsub float %3780, %3782
  %3790 = fdiv float %3789, %3786
  %3791 = fsub float %3788, %3782
  %3792 = fdiv float %3791, %3786
  %3793 = call float @dx.op.binary.f32(i32 35, float %3792, float 1.500000e+00), !dx.precise !29
  %3794 = fmul float %3793, %3793
  %3795 = fdiv float %3790, %3794
  %3796 = fadd float %3795, 1.000000e+00
  %3797 = fmul float %3790, %3796
  %3798 = fadd float %3790, 1.000000e+00
  %3799 = fdiv float %3797, %3798
  %3800 = call float @dx.op.binary.f32(i32 36, float %3799, float 1.000000e+00), !dx.precise !29
  %3801 = fmul float %3786, %3800
  %3802 = fadd float %3782, %3801
  br label %3803
; <label>:3803
  %3804 = phi float [ %3802, %3784 ], [ %3780, %3774 ]
  %3805 = fcmp ogt float %3779, 0x3EB0C6F7A0000000
  br i1 %3805, label %3806, label %3811
; <label>:3806
  %3807 = fdiv float %3804, %3779
  %3808 = fmul float %695, %3807
  %3809 = fmul float %696, %3807
  %3810 = fmul float %697, %3807
  br label %3811
; <label>:3811
  %3812 = phi float [ %3808, %3806 ], [ 0.000000e+00, %3803 ]
  %3813 = phi float [ %3809, %3806 ], [ 0.000000e+00, %3803 ]
  %3814 = phi float [ %3810, %3806 ], [ 0.000000e+00, %3803 ]
  %3815 = call float @dx.op.binary.f32(i32 35, float %695, float 0.000000e+00), !dx.precise !29
  %3816 = fcmp ugt float %3815, %3782
  br i1 %3816, label %3817, label %3836
; <label>:3817
  %3818 = fsub float %81, %3782
  %3819 = call float @dx.op.binary.f32(i32 35, float %3818, float 0x3F1A36E2E0000000), !dx.precise !29
  %3820 = fmul float %81, 2.500000e+00
  %3821 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %3820), !dx.precise !29
  %3822 = fsub float %3815, %3782
  %3823 = fdiv float %3822, %3819
  %3824 = fsub float %3821, %3782
  %3825 = fdiv float %3824, %3819
  %3826 = call float @dx.op.binary.f32(i32 35, float %3825, float 1.500000e+00), !dx.precise !29
  %3827 = fmul float %3826, %3826
  %3828 = fdiv float %3823, %3827
  %3829 = fadd float %3828, 1.000000e+00
  %3830 = fmul float %3823, %3829
  %3831 = fadd float %3823, 1.000000e+00
  %3832 = fdiv float %3830, %3831
  %3833 = call float @dx.op.binary.f32(i32 36, float %3832, float 1.000000e+00), !dx.precise !29
  %3834 = fmul float %3819, %3833
  %3835 = fadd float %3782, %3834
  br label %3836
; <label>:3836
  %3837 = phi float [ %3835, %3817 ], [ %3815, %3811 ]
  %3838 = call float @dx.op.binary.f32(i32 35, float %696, float 0.000000e+00), !dx.precise !29
  %3839 = fcmp ugt float %3838, %3782
  br i1 %3839, label %3840, label %3859
; <label>:3840
  %3841 = fsub float %81, %3782
  %3842 = call float @dx.op.binary.f32(i32 35, float %3841, float 0x3F1A36E2E0000000), !dx.precise !29
  %3843 = fmul float %81, 2.500000e+00
  %3844 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %3843), !dx.precise !29
  %3845 = fsub float %3838, %3782
  %3846 = fdiv float %3845, %3842
  %3847 = fsub float %3844, %3782
  %3848 = fdiv float %3847, %3842
  %3849 = call float @dx.op.binary.f32(i32 35, float %3848, float 1.500000e+00), !dx.precise !29
  %3850 = fmul float %3849, %3849
  %3851 = fdiv float %3846, %3850
  %3852 = fadd float %3851, 1.000000e+00
  %3853 = fmul float %3846, %3852
  %3854 = fadd float %3846, 1.000000e+00
  %3855 = fdiv float %3853, %3854
  %3856 = call float @dx.op.binary.f32(i32 36, float %3855, float 1.000000e+00), !dx.precise !29
  %3857 = fmul float %3842, %3856
  %3858 = fadd float %3782, %3857
  br label %3859
; <label>:3859
  %3860 = phi float [ %3858, %3840 ], [ %3838, %3836 ]
  %3861 = call float @dx.op.binary.f32(i32 35, float %697, float 0.000000e+00), !dx.precise !29
  %3862 = fcmp ugt float %3861, %3782
  br i1 %3862, label %3863, label %3882
; <label>:3863
  %3864 = fsub float %81, %3782
  %3865 = call float @dx.op.binary.f32(i32 35, float %3864, float 0x3F1A36E2E0000000), !dx.precise !29
  %3866 = fmul float %81, 2.500000e+00
  %3867 = call float @dx.op.binary.f32(i32 35, float 1.000000e+01, float %3866), !dx.precise !29
  %3868 = fsub float %3861, %3782
  %3869 = fdiv float %3868, %3865
  %3870 = fsub float %3867, %3782
  %3871 = fdiv float %3870, %3865
  %3872 = call float @dx.op.binary.f32(i32 35, float %3871, float 1.500000e+00), !dx.precise !29
  %3873 = fmul float %3872, %3872
  %3874 = fdiv float %3869, %3873
  %3875 = fadd float %3874, 1.000000e+00
  %3876 = fmul float %3869, %3875
  %3877 = fadd float %3869, 1.000000e+00
  %3878 = fdiv float %3876, %3877
  %3879 = call float @dx.op.binary.f32(i32 36, float %3878, float 1.000000e+00), !dx.precise !29
  %3880 = fmul float %3865, %3879
  %3881 = fadd float %3782, %3880
  br label %3882
; <label>:3882
  %3883 = phi float [ %3881, %3863 ], [ %3861, %3859 ]
  %3884 = call float @dx.op.binary.f32(i32 35, float %3813, float %3814), !dx.precise !29
  %3885 = call float @dx.op.binary.f32(i32 35, float %3812, float %3884), !dx.precise !29
  %3886 = fcmp ogt float %3885, %81
  %3887 = fadd float %3804, 0x3EB0C6F7A0000000
  %3888 = fcmp ogt float %3885, %3887
  %3889 = and i1 %3886, %3888
  br i1 %3889, label %3890, label %3904
; <label>:3890
  %3891 = fsub float %81, %3804
  %3892 = fsub float %3885, %3804
  %3893 = fdiv float %3891, %3892
  %3894 = call float @dx.op.unary.f32(i32 7, float %3893), !dx.precise !29
  %3895 = fsub float %3812, %3804
  %3896 = fsub float %3813, %3804
  %3897 = fsub float %3814, %3804
  %3898 = fmul float %3895, %3894
  %3899 = fmul float %3896, %3894
  %3900 = fmul float %3897, %3894
  %3901 = fadd float %3804, %3898
  %3902 = fadd float %3804, %3899
  %3903 = fadd float %3804, %3900
  br label %3904
; <label>:3904
  %3905 = phi float [ %3901, %3890 ], [ %3812, %3882 ]
  %3906 = phi float [ %3902, %3890 ], [ %3813, %3882 ]
  %3907 = phi float [ %3903, %3890 ], [ %3814, %3882 ]
  %3908 = call float @dx.op.binary.f32(i32 35, float %3905, float 0.000000e+00), !dx.precise !29
  %3909 = call float @dx.op.binary.f32(i32 35, float %3906, float 0.000000e+00), !dx.precise !29
  %3910 = call float @dx.op.binary.f32(i32 35, float %3907, float 0.000000e+00), !dx.precise !29
  %3911 = call float @dx.op.binary.f32(i32 36, float %3908, float %81), !dx.precise !29
  %3912 = call float @dx.op.binary.f32(i32 36, float %3909, float %81), !dx.precise !29
  %3913 = call float @dx.op.binary.f32(i32 36, float %3910, float %81), !dx.precise !29
  %3914 = call float @dx.op.binary.f32(i32 35, float %3837, float 0.000000e+00), !dx.precise !29
  %3915 = call float @dx.op.binary.f32(i32 35, float %3860, float 0.000000e+00), !dx.precise !29
  %3916 = call float @dx.op.binary.f32(i32 35, float %3883, float 0.000000e+00), !dx.precise !29
  %3917 = call float @dx.op.binary.f32(i32 36, float %3914, float %81), !dx.precise !29
  %3918 = call float @dx.op.binary.f32(i32 36, float %3915, float %81), !dx.precise !29
  %3919 = call float @dx.op.binary.f32(i32 36, float %3916, float %81), !dx.precise !29
  %3920 = call float @dx.op.unary.f32(i32 7, float %3775), !dx.precise !29
  %3921 = fsub float %3911, %3917
  %3922 = fsub float %3912, %3918
  %3923 = fsub float %3913, %3919
  %3924 = fmul float %3921, %3920
  %3925 = fmul float %3922, %3920
  %3926 = fmul float %3920, %3923
  %3927 = fadd float %3917, %3924
  %3928 = fadd float %3918, %3925
  %3929 = fadd float %3919, %3926
  %3930 = fcmp ogt float %3777, 0x3F50624DE0000000
  %3931 = fcmp ogt float %3804, 0x3FC70A3D80000000
  %3932 = and i1 %3930, %3931
  br i1 %3932, label %3933, label %3953
; <label>:3933
  %3934 = call float @dx.op.dot3.f32(i32 55, float %3927, float %3928, float %3929, float 0x3FD16C3200000000, float 0x3FE59213C0000000, float 0x3FAB7D3160000000), !dx.precise !29
  %3935 = call float @dx.op.binary.f32(i32 35, float %3934, float 0.000000e+00), !dx.precise !29
  %3936 = fadd float %3935, 0xBFC70A3D80000000
  %3937 = fadd float %81, 0xBFC70A3D80000000
  %3938 = call float @dx.op.binary.f32(i32 35, float %3937, float 0x3FB99999A0000000), !dx.precise !29
  %3939 = fdiv float %3936, %3938
  %3940 = call float @dx.op.unary.f32(i32 7, float %3939), !dx.precise !29
  %3941 = fmul float %3777, %3940
  %3942 = fmul float %3940, %3941
  %3943 = call float @dx.op.unary.f32(i32 7, float %3942), !dx.precise !29
  %3944 = fsub float %3935, %3927
  %3945 = fsub float %3935, %3928
  %3946 = fsub float %3935, %3929
  %3947 = fmul float %3944, %3943
  %3948 = fmul float %3945, %3943
  %3949 = fmul float %3946, %3943
  %3950 = fadd float %3927, %3947
  %3951 = fadd float %3928, %3948
  %3952 = fadd float %3929, %3949
  br label %3953
; <label>:3953
  %3954 = phi float [ %3950, %3933 ], [ %3927, %3904 ]
  %3955 = phi float [ %3951, %3933 ], [ %3928, %3904 ]
  %3956 = phi float [ %3952, %3933 ], [ %3929, %3904 ]
  %3957 = call float @dx.op.binary.f32(i32 35, float %3954, float 0.000000e+00), !dx.precise !29
  %3958 = call float @dx.op.binary.f32(i32 35, float %3955, float 0.000000e+00), !dx.precise !29
  %3959 = call float @dx.op.binary.f32(i32 35, float %3956, float 0.000000e+00), !dx.precise !29
  %3960 = call float @dx.op.binary.f32(i32 36, float %3957, float %81), !dx.precise !29
  %3961 = call float @dx.op.binary.f32(i32 36, float %3958, float %81), !dx.precise !29
  %3962 = call float @dx.op.binary.f32(i32 36, float %3959, float %81), !dx.precise !29
  br label %3963
; <label>:3963
  %3964 = phi float [ %884, %877 ], [ %1125, %1118 ], [ %1283, %1276 ], [ %3771, %3755 ], [ %3960, %3953 ]
  %3965 = phi float [ %885, %877 ], [ %1126, %1118 ], [ %1284, %1276 ], [ %3772, %3755 ], [ %3961, %3953 ]
  %3966 = phi float [ %886, %877 ], [ %1127, %1118 ], [ %1285, %1276 ], [ %3773, %3755 ], [ %3962, %3953 ]
  %3967 = fmul float %79, %3964
  %3968 = fmul float %79, %3965
  %3969 = fmul float %79, %3966
  %3970 = icmp sgt i32 %27, 9
  br i1 %3970, label %3971, label %3985
; <label>:3971
  %3972 = icmp eq i32 %27, 10
  %3973 = select i1 %3972, float %340, float %485
  %3974 = select i1 %3972, float %346, float %486
  %3975 = select i1 %3972, float %352, float %487
  %3976 = fmul float %3973, 1.000000e+02
  %3977 = fmul float %3974, 1.000000e+02
  %3978 = fmul float %3975, 1.000000e+02
  %3979 = fcmp olt float %16, 4.000000e+00
  %3980 = fcmp olt float %17, 4.000000e+00
  %3981 = and i1 %3979, %3980
  br i1 %3981, label %3982, label %3985
; <label>:3982
  %3983 = select i1 %3972, float 1.000000e+03, float 0.000000e+00
  %3984 = select i1 %3972, float 0.000000e+00, float 1.000000e+03
  br label %3985
; <label>:3985
  %3986 = phi float [ %331, %321 ], [ %3983, %3982 ], [ %3976, %3971 ], [ %3967, %3963 ], [ %13, %70 ], [ %13, %0 ]
  %3987 = phi float [ %332, %321 ], [ 0.000000e+00, %3982 ], [ %3977, %3971 ], [ %3968, %3963 ], [ %14, %70 ], [ %14, %0 ]
  %3988 = phi float [ %333, %321 ], [ %3984, %3982 ], [ %3978, %3971 ], [ %3969, %3963 ], [ %15, %70 ], [ %15, %0 ]
  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 0, float %3986)
  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float %3987)
  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 2, float %3988)
  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 3, float 1.000000e+00)
  ret void
}
