#define DEBUG
using System;

class Program
{
    void Method()
    {
        void Bar()
        {
#if DEBUG
            Console.WriteLine(0);
#else
            Console.WriteLine(1);
#endif
        }
    }
}