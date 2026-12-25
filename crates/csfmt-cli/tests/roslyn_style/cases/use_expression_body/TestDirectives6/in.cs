#define RELEASE
using System;

class Program
{
    void Method()
    {
#if DEBUG
        Console.WriteLine(0);
#else
        throw new System.NotImplementedException();
#endif
    }
}