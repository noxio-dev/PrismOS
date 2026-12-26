// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// LLVM at work on PrismOS, used the way rustc uses it: parse a module, run
// the O2 passes, write an object file, two modules at a time.
//
//   llvmtest <dir>     writes <dir>/main.o and <dir>/work.o
#include <string>
#include <thread>

#include "llvm/AsmParser/Parser.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/IR/Verifier.h"
#include "llvm/MC/TargetRegistry.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Support/FileSystem.h"
#include "llvm/Support/SourceMgr.h"
#include "llvm/Support/TargetSelect.h"
#include "llvm/Support/raw_ostream.h"
#include "llvm/Target/TargetMachine.h"
#include "llvm/TargetParser/Host.h"

using namespace llvm;

static const char *const Triple_ = "x86_64-unknown-prismos";

// Sum of the squares below n, through memory: the passes promote it, turn
// the loop into a formula or vectorize it.
static const char *const Work = R"(
define i64 @work(i64 %n) {
entry:
  %s = alloca i64
  store i64 0, ptr %s
  br label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %next, %loop ]
  %sq = mul i64 %i, %i
  %old = load i64, ptr %s
  %new = add i64 %old, %sq
  store i64 %new, ptr %s
  %next = add i64 %i, 1
  %more = icmp ult i64 %next, %n
  br i1 %more, label %loop, label %done
done:
  %r = load i64, ptr %s
  ret i64 %r
}
)";

static const char *const Main = R"(
@fmt = private constant [38 x i8] c"compiled by LLVM on PrismOS: %ld %.3f\00"
declare i64 @work(i64)
declare i32 @printf(ptr, ...)
declare i32 @putchar(i32)
define i32 @main() {
  %w = call i64 @work(i64 1000)
  %d = sitofp i64 %w to double
  %h = fdiv double %d, 8.0
  %1 = call i32 (ptr, ...) @printf(ptr @fmt, i64 %w, double %h)
  %2 = call i32 @putchar(i32 10)
  ret i32 0
}
)";

static bool fail(const Twine &What) {
  errs() << "FAIL " << What << "\n";
  return false;
}

static bool compile(const char *IR, const std::string &Path) {
  LLVMContext Ctx;
  SMDiagnostic Diag;
  std::unique_ptr<Module> M = parseAssemblyString(IR, Diag, Ctx);
  if (!M)
    return fail(Diag.getMessage());
  Triple TT(Triple_);
  std::string Err;
  const Target *T = TargetRegistry::lookupTarget(TT, Err);
  if (!T)
    return fail(Err);
  std::unique_ptr<TargetMachine> TM(T->createTargetMachine(
      TT, "x86-64", "", TargetOptions(), Reloc::PIC_, std::nullopt,
      CodeGenOptLevel::Default));
  M->setTargetTriple(TT);
  M->setDataLayout(TM->createDataLayout());

  LoopAnalysisManager LAM;
  FunctionAnalysisManager FAM;
  CGSCCAnalysisManager CGAM;
  ModuleAnalysisManager MAM;
  PassBuilder PB(TM.get());
  PB.registerModuleAnalyses(MAM);
  PB.registerCGSCCAnalyses(CGAM);
  PB.registerFunctionAnalyses(FAM);
  PB.registerLoopAnalyses(LAM);
  PB.crossRegisterProxies(LAM, FAM, CGAM, MAM);
  PB.buildPerModuleDefaultPipeline(OptimizationLevel::O2).run(*M, MAM);
  if (verifyModule(*M, &errs()))
    return fail("the optimized module is not valid");
  if (Function *F = M->getFunction("work"); F && !F->isDeclaration())
    for (Instruction &I : F->getEntryBlock())
      if (isa<AllocaInst>(I))
        return fail("the passes left the alloca");

  std::error_code EC;
  raw_fd_ostream Out(Path, EC, sys::fs::OF_None);
  if (EC)
    return fail(Path + ": " + EC.message());
  legacy::PassManager PM;
  if (TM->addPassesToEmitFile(PM, Out, nullptr, CodeGenFileType::ObjectFile))
    return fail("no object files for this target");
  PM.run(*M);
  Out.close();
  return Out.has_error() ? fail(Path + ": write error") : true;
}

int main(int argc, char **argv) {
  if (argc != 2)
    return errs() << "usage: llvmtest <dir>\n", 2;
  LLVMInitializeX86TargetInfo();
  LLVMInitializeX86Target();
  LLVMInitializeX86TargetMC();
  LLVMInitializeX86AsmPrinter();
  std::string Dir = argv[1];
  outs() << "LLVM " << LLVM_VERSION_STRING << " on "
         << sys::getDefaultTargetTriple() << ", cpu " << sys::getHostCPUName()
         << ", from " << sys::fs::getMainExecutable(argv[0], nullptr) << "\n";

  // A broken module must be an error message, not a crash.
  {
    LLVMContext Ctx;
    SMDiagnostic Diag;
    if (parseAssemblyString("define i32 @f( {", Diag, Ctx))
      return fail("a broken module was accepted"), 1;
  }
  bool A = false, B = false;
  std::thread One([&] { A = compile(Work, Dir + "/work.o"); });
  std::thread Two([&] { B = compile(Main, Dir + "/main.o"); });
  One.join();
  Two.join();
  if (!A || !B)
    return 1;
  outs() << "PASS llvmtest\n";
  return 0;
}
